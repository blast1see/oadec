//! Dolby Atmos Master Format writer: `<name>.atmos` (presentation description),
//! `<name>.atmos.metadata` (element events) and `<name>.atmos.audio` (CAF).
//!
//! There is no public specification of DAMF. The layout follows what the Dolby
//! encoder accepts: version 0.5.1 headers as the other public decoder writes
//! them (Apache-2.0, read for facts), with a full first event per element and
//! only the changed fields in later events.

use std::collections::{BTreeMap, VecDeque};
use std::fs::File;
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};

use oadec_emdf::oamd::{Balance, BedChannel, Gain, TRIM_CONFIGS, TrimConfig};

use crate::caf::{CafFormat, CafWriter};
use crate::loss::{LossKind, LossLedger};
use crate::program::{
    BedState, DAMF_BED_ORDER, ElementState, Event, FIRST_OBJECT_ID, IsfPolicy, ObjectState,
    Program, STANDARD_BED, WarpMode, bed_channel_id, damf_channel_name, written_trim, zones_name,
};
use crate::staged::{Closed, Staged, discard_all, settle};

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
    /// A file of the set could not be made, written or closed, as
    /// [`DamfError::Io`] says it, and a file made for the set could not be
    /// taken back: `lines` says each such file, as
    /// [`crate::remove_taken_back`] returns it, for the caller to say before
    /// the error. Written as `error` alone.
    #[error("{error}")]
    NotTakenBack {
        /// What failed.
        error: io::Error,
        /// A line for each file left, in the order they were made.
        lines: Vec<String>,
    },
}

impl DamfError {
    /// `error`, after taking back `made`, the files made for the set.
    fn after_taking_back(error: io::Error, made: Vec<Staged>) -> Self {
        let lines = discard_all(made);
        if lines.is_empty() {
            Self::Io(error)
        } else {
            Self::NotTakenBack { error, lines }
        }
    }
}

/// The text of the `.atmos` file but for the names of the other two, which
/// are those the files have in the end: a partial set names its own.
#[derive(Debug)]
pub(crate) struct Header {
    /// What stands before the names, and what after them.
    pub(crate) before: String,
    pub(crate) after: String,
}

impl Header {
    /// The text for a set whose files are `names`, the `.atmos` file first.
    /// An audio file that is not among them has the name that goes with it.
    pub(crate) fn text(&self, names: &[PathBuf]) -> String {
        let root = &names[0];
        let mut audio = root.as_os_str().to_os_string();
        audio.push(".audio");
        let audio = names.get(2).cloned().unwrap_or_else(|| audio.into());
        // a name says a file of the same folder
        let name = |path: &Path| match path.file_name() {
            Some(name) if path.parent() == root.parent() => yaml_text(&name.to_string_lossy()),
            _ => yaml_text(&path.to_string_lossy()),
        };
        format!(
            "{}    metadata: {}\n    audio: {}\n{}",
            self.before,
            name(&names[1]),
            name(&audio),
            self.after
        )
    }
}

/// `text` as the value of a field: as it is where YAML reads it back so,
/// which every name without a character of its syntax in the wrong place is,
/// and otherwise in quotes. ` #` begins a comment there and `: ` a value.
fn yaml_text(text: &str) -> String {
    // line breaks of YAML 1.1 among them, and what a stream may not hold
    let unprintable = |c: char| {
        c.is_control()
            || matches!(
                c,
                '\u{2028}' | '\u{2029}' | '\u{FEFF}' | '\u{FFFE}' | '\u{FFFF}'
            )
    };
    if text.contains(unprintable) {
        let mut quoted = String::from("\"");
        for c in text.chars() {
            match c {
                '"' | '\\' => quoted.extend(['\\', c]),
                // all of them are in the first plane
                c if unprintable(c) => quoted.push_str(&format!("\\u{:04X}", u32::from(c))),
                c => quoted.push(c),
            }
        }
        return quoted + "\"";
    }
    let indicator = |c: char| " ,[]{}#&*!|>'\"%@`".contains(c);
    let quoted = text.starts_with(indicator)
        || ["- ", "? "].iter().any(|start| text.starts_with(start))
        || [" #", ": "].iter().any(|inside| text.contains(inside))
        || text.ends_with([' ', ':']);
    if quoted {
        format!("'{}'", text.replace('\'', "''"))
    } else {
        text.to_string()
    }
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

/// The most events that wait for the audio at a time. A stream says how far
/// off an event is, 87 seconds in TrueHD, and could say any number of them
/// before the audio is there.
const MOST_HELD: usize = 1 << 20;

/// Why an event is one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Emission {
    /// It is the first of its element, and written in full.
    First,
    /// It differs from the state before it, and is left out where the file
    /// says its state already.
    Changed,
    /// It repeats the state before it, as was asked for (`--all-events`).
    Asked,
}

impl Emission {
    fn of(event: &Event) -> Self {
        if event.previous.is_none() {
            Self::First
        } else if event.unasked() {
            Self::Changed
        } else {
            Self::Asked
        }
    }
}

/// What is kept of an [`Event`] that waits: all that it takes to write it.
#[derive(Debug)]
struct Held {
    sample_pos: u64,
    state: ElementState,
    id: u32,
    emission: Emission,
}

const _: () = assert!(size_of::<Held>() <= 64);

impl Held {
    fn of(event: &Event) -> Self {
        Self {
            sample_pos: event.sample_pos,
            state: event.state.clone(),
            id: event.id,
            emission: Emission::of(event),
        }
    }
}

/// Streaming DAMF writer. The files are written beside their names
/// ([`Staged`]) and take them once the set is whole; a writer that is dropped
/// leaves nothing, and the set that was there as it was.
#[derive(Debug)]
pub struct DamfWriter {
    header: Header,
    atmos: File,
    audio: Audio,
    metadata: BufWriter<File>,
    /// The files made, the `.atmos` file first. They are dropped after their
    /// writers, which have them open.
    staged: Vec<Staged>,
    /// Audio channel of each element in stream order.
    slots: Vec<Slot>,
    channels: usize,
    events: u64,
    /// Per element, from its first event on: the sample position last written
    /// (the metadata is streamed, so an earlier event cannot be moved, only
    /// declared) and the state a reader of the file holds.
    in_file: BTreeMap<u32, (u64, ElementState)>,
    /// Events not known to be before the end of the audio yet, as they came.
    held: VecDeque<Held>,
    /// Every event before this sample is before the end.
    reached: u64,
    /// The end, of a set without audio that was told it.
    end: Option<u64>,
    frame: Vec<i32>,
    /// The channels of the rows of one call of `write_frames`.
    rows: Vec<i32>,
    paths: [PathBuf; 3],
    losses: LossLedger,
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
    /// Makes the files of `<dir>/<base>.atmos{,.metadata,.audio}` for
    /// `program`, each beside its name.
    pub fn create(
        dir: &Path,
        base: &str,
        program: &Program,
        sample_rate: u32,
        options: &DamfOptions,
    ) -> Result<Self, DamfError> {
        Self::create_files(dir, base, program, sample_rate, options, true)
    }

    /// Makes the DAMF header and metadata files with the same contents as
    /// a complete set. The audio file is left alone, also where one of the two
    /// names is a link to it: the link is replaced.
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
        let before = std::mem::take(&mut atmos);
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
        let header = Header {
            before,
            after: atmos,
        };
        let make = if with_audio {
            Staged::create
        } else {
            Staged::create_over_link
        };
        // a file of the set that cannot be made takes back the ones made
        // before it: the output must contain every file requested
        let mut staged: Vec<Staged> = Vec::new();
        let mut open = |path: &Path| -> io::Result<File> {
            let (file, out) = make(path).map_err(|e| crate::making(path, e))?;
            staged.push(if staged.is_empty() {
                file.as_root()
            } else {
                file
            });
            Ok(out)
        };
        let files = (|| -> io::Result<_> {
            let atmos = open(&atmos_path)?;
            let mut metadata = BufWriter::new(open(&metadata_path)?);
            writeln!(metadata, "sampleRate: {sample_rate}")?;
            writeln!(metadata, "events:")?;
            let audio = if with_audio {
                let out = BufWriter::with_capacity(4 << 20, open(&audio_path)?);
                let format = CafFormat::damf(sample_rate, channels as u32);
                Audio::Caf(CafWriter::start(out, &format)?)
            } else {
                Audio::Omitted
            };
            Ok((atmos, metadata, audio))
        })();
        let (atmos, metadata, audio) = match files {
            Ok(files) => files,
            Err(error) => return Err(DamfError::after_taking_back(error, staged)),
        };
        Ok(Self {
            staged,
            header,
            atmos,
            audio,
            metadata,
            slots,
            channels,
            events: 0,
            in_file: BTreeMap::new(),
            held: VecDeque::new(),
            reached: 0,
            end: None,
            frame: vec![0; channels],
            rows: Vec::new(),
            paths: [atmos_path, metadata_path, audio_path],
            losses,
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
            .map_err(|e| crate::writing(&self.paths[2], e))?;
        self.reach(self.reached + 1)
    }

    /// Writes many frames: `rows` holds the element samples of each frame in
    /// stream order, `elements` of them per row. A set without audio takes
    /// rows of no elements: they say how far its audio would be, which is what
    /// the events wait for.
    pub fn write_frames<'a>(
        &mut self,
        rows: impl Iterator<Item = &'a [i32]>,
        elements: usize,
    ) -> io::Result<()> {
        if elements == 0 && matches!(self.audio, Audio::Omitted) {
            return self.reach(self.reached + rows.count() as u64);
        }
        // the channels of every row in one buffer, which is kept from call
        // to call; a channel no element is written to is silence
        self.rows.clear();
        let mut frames = 0;
        for row in rows {
            frames += 1;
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
            .map_err(|e| crate::writing(&self.paths[2], e))?;
        self.reach(self.reached + frames)
    }

    /// Takes one event. It is written once the audio is past it, in the order
    /// the events came, and [`DamfWriter::seal`] drops and counts the ones at or
    /// after the end. A set without audio writes them all unless it is told
    /// its end ([`DamfWriter::ends_at`]), and holds them until it is closed
    /// unless it is told its frames as they pass ([`DamfWriter::write_frames`]).
    ///
    /// # Errors
    /// When the metadata cannot be written, and where 1 048 576 events wait
    /// for the audio and it has begun. A set told of no frame yet holds as
    /// many as it is given.
    pub fn push_event(&mut self, event: &Event) -> io::Result<()> {
        let event = Held::of(event);
        if self.held.is_empty() && event.sample_pos < self.reached {
            return self.write_event(&event);
        }
        if self.reached > 0 && self.held.len() >= MOST_HELD {
            let error = io::Error::other(format!(
                "{} events wait for the audio already, the first of them for sample {}",
                self.held.len(),
                self.held[0].sample_pos
            ));
            return Err(crate::writing(&self.paths[1], error));
        }
        self.held.push_back(event);
        Ok(())
    }

    /// Says where a set without audio ends, in samples, before it is closed.
    pub fn ends_at(&mut self, frames: u64) {
        self.end = Some(frames);
    }

    /// Writes the events held that are before `sample`, which is before the
    /// end, up to the first that is not.
    fn reach(&mut self, sample: u64) -> io::Result<()> {
        self.reached = self.reached.max(sample);
        while let Some(event) = self.held.pop_front_if(|e| e.sample_pos < self.reached) {
            self.write_event(&event)?;
        }
        Ok(())
    }

    /// Writes the events still held, but for those at or after the end.
    fn write_held(&mut self) -> io::Result<()> {
        let end = match self.audio {
            Audio::Caf(_) => self.reached,
            Audio::Omitted => self.end.unwrap_or(u64::MAX),
        };
        for event in std::mem::take(&mut self.held) {
            if event.sample_pos < end {
                self.write_event(&event)?;
            } else {
                self.losses
                    .note(LossKind::EventBeyondEndDropped, event.id, event.sample_pos);
            }
        }
        Ok(())
    }

    /// Writes one event: full on the first occurrence of an element, the
    /// fields that are not what the file says afterwards. An update the file
    /// has no field for is not written, but for one that repeats the state
    /// before it, which comes only where every update is asked for.
    fn write_event(&mut self, event: &Held) -> io::Result<()> {
        let held = self
            .in_file
            .get(&event.id)
            .filter(|_| event.emission != Emission::First);
        // After a restatement without timing, which is no event and sets the
        // ramp in force to 0, the next update differs from the state before it
        // by that ramp alone, and the file says it already.
        if event.emission == Emission::Changed
            && held.is_some_and(|(_, state)| *state == event.state)
        {
            return Ok(());
        }
        let mut text = format!(
            "  - ID: {}\n    samplePos: {}\n",
            event.id, event.sample_pos
        );
        let head = text.len();
        match (&event.state, held) {
            (ElementState::Bed(s), Some((_, ElementState::Bed(p)))) => {
                bed_fields(&mut text, s, Some(p));
            }
            (ElementState::Bed(s), _) => bed_fields(&mut text, s, None),
            (ElementState::Object(s), Some((_, ElementState::Object(p)))) => {
                object_fields(&mut text, s, Some(p));
            }
            (ElementState::Object(s), _) => object_fields(&mut text, s, None),
        }
        if let ElementState::Object(s) = &event.state
            && s.size_axes_differ()
        {
            self.losses
                .note(LossKind::SizeAxesCollapsed, event.id, event.sample_pos);
        }
        let last = self.in_file.get(&event.id).map(|(at, _)| *at);
        if text.len() == head && event.emission != Emission::Asked {
            let at = last.unwrap_or(event.sample_pos);
            self.in_file.insert(event.id, (at, event.state.clone()));
            return Ok(());
        }
        if last.is_some_and(|last| event.sample_pos < last) {
            self.losses
                .note(LossKind::OutOfOrderWrittenAsIs, event.id, event.sample_pos);
        }
        self.in_file
            .insert(event.id, (event.sample_pos, event.state.clone()));
        self.metadata
            .write_all(text.as_bytes())
            .map_err(|e| crate::writing(&self.paths[1], e))?;
        self.events += 1;
        Ok(())
    }

    /// Closes the files: they are whole then and not yet under their names
    /// ([`settle`]). A metadata-only writer
    /// reports zero audio frames.
    ///
    /// # Errors
    /// When a file cannot be written or closed: every file made is taken back.
    pub fn seal(mut self) -> Result<(DamfSummary, Closed), DamfError> {
        let events = self.write_held();
        let Self {
            staged,
            header,
            mut atmos,
            audio,
            mut metadata,
            paths,
            ..
        } = self;
        let named = |k: usize| {
            let path = &paths[k];
            move |e| crate::writing(path, e)
        };
        // each file is closed before the set is taken back or moved, which
        // Windows needs
        let closed = (|| {
            events?;
            let frames = audio.finish().map_err(named(2))?;
            let flushed = metadata.flush();
            drop(metadata);
            flushed.map_err(named(1))?;
            let written = atmos.write_all(header.text(&paths).as_bytes());
            drop(atmos);
            written.map_err(named(0))?;
            Ok(frames)
        })();
        let frames = match closed {
            Ok(frames) => frames,
            Err(error) => return Err(DamfError::after_taking_back(error, staged)),
        };
        let summary = DamfSummary {
            frames,
            events: self.events,
            channels: self.channels,
            losses: self.losses,
        };
        Ok((summary, Closed::set(staged, header)))
    }

    /// Closes the files and gives them their names. A set that cannot have
    /// them is kept beside them, and the error says where.
    ///
    /// # Errors
    /// Those of [`DamfWriter::seal`], and where a name cannot be had.
    pub fn finish(self) -> Result<DamfSummary, DamfError> {
        let (summary, closed) = self.seal()?;
        let settled = settle(vec![closed], None, |_| false);
        match settled.error {
            Some(error) if settled.lines.is_empty() => Err(error.into()),
            Some(error) => Err(DamfError::NotTakenBack {
                error,
                lines: settled.lines,
            }),
            None => Ok(summary),
        }
    }

    /// Takes the files made away. Gives a line for each that could not be
    /// removed.
    #[must_use]
    pub fn discard(self) -> Vec<String> {
        // closed first, which Windows needs
        drop((self.atmos, self.audio, self.metadata));
        discard_all(self.staged)
    }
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

fn bed_fields(text: &mut String, s: &BedState, prev: Option<&BedState>) {
    let p = prev.cloned().unwrap_or_else(|| s.clone());
    field!(text, prev, "active", s.active, p.active, |v: bool| v);
    field!(text, prev, "importance", s.importance, p.importance, num);
    field!(text, prev, "gain", s.gain, p.gain, gain_text);
    field!(text, prev, "rampLength", s.ramp, p.ramp, |v: u32| v);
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

fn object_fields(text: &mut String, s: &ObjectState, prev: Option<&ObjectState>) {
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
    field!(text, prev, "rampLength", s.ramp, p.ramp, |v: u32| v);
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

    fn temp(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("oadec-damf-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// The low-frequency channel and one object.
    fn one_object() -> Program {
        Program {
            beds: vec![vec![BedChannel::LFE]],
            isf_index: None,
            isf_objects: 0,
            dynamic_objects: 1,
        }
    }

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
            w.finish().unwrap();
            std::fs::read_to_string(dir.join("w.atmos")).unwrap()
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
    /// counted, and a depth- or height-only change is counted and is no event.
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
            DamfWriter::create_metadata(&dir, "t", &program, 48000, &DamfOptions::default())
                .unwrap();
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
        assert_eq!(summary.events, 1);
        assert!(!md.contains("samplePos: 1536"), "{md}");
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

    /// Files of an earlier set that another program holds are no obstacle to
    /// a set that cannot be made, which leaves them as they are: up to round
    /// 18 they were emptied, and said to be what could not be taken back.
    #[cfg(windows)]
    #[test]
    fn r12_p5_a_set_half_made_leaves_the_files_another_program_holds() {
        use std::os::windows::fs::OpenOptionsExt as _;
        let dir = temp("held");
        std::fs::create_dir(dir.join("t.atmos.audio")).unwrap();
        let held = ["t.atmos", "t.atmos.metadata"].map(|name| {
            let path = dir.join(name);
            std::fs::write(&path, b"held").unwrap();
            let file = std::fs::OpenOptions::new()
                .read(true)
                .share_mode(0x1 | 0x2)
                .open(&path)
                .unwrap();
            (path, file)
        });
        let made = DamfWriter::create(&dir, "t", &one_object(), 48000, &DamfOptions::default());
        let Err(DamfError::Io(error)) = made else {
            panic!("the audio file cannot be made, and the others go")
        };
        let named = dir.join("t.atmos.audio").display().to_string();
        assert!(error.to_string().contains(&named), "{error}");
        for (path, _) in &held {
            assert_eq!(std::fs::read(path).unwrap(), b"held");
        }
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 3);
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
            DamfWriter::create_metadata(&dir, "t", &program, 48000, &DamfOptions::default())
                .unwrap();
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

    /// The events of a set without audio do not wait for its end where it is
    /// told its frames as they pass, but for those past the frames told.
    #[test]
    fn events_without_audio_wait_for_the_frames_told_only() {
        let dir = temp("told");
        let program = one_object();
        let mut w =
            DamfWriter::create_metadata(&dir, "t", &program, 48_000, &DamfOptions::default())
                .unwrap();
        let mut previous = None;
        let mut event = |sample_pos| {
            let state = ElementState::Object(object([sample_pos as f32, 0.0, 0.0], Gain::Db(0)));
            Event {
                id: 10,
                sample_pos,
                previous: previous.replace(state.clone()),
                state,
            }
        };
        for frame in 0..1000 {
            for offset in [0, 40, 80] {
                w.push_event(&event(frame * 40 + offset)).unwrap();
            }
            w.write_frames(std::iter::repeat_n(&[][..], 40), 0).unwrap();
            assert_eq!(w.held.len(), if frame == 0 { 2 } else { 4 }, "{frame}");
        }
        w.ends_at(40_000);
        let summary = w.finish().unwrap();
        assert_eq!(summary.losses.count(LossKind::EventBeyondEndDropped), 3);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Once the audio has begun, no more events wait for it than the writer
    /// has room for: the next is an error that names the file, and nothing
    /// of the set is left. Room comes with the audio. A set that was told of
    /// no frame holds what it is given.
    #[test]
    fn r20_p8_events_wait_for_the_audio_up_to_a_number() {
        let dir = temp("most-held");
        let program = one_object();
        let state = ElementState::Object(object([0.0; 3], Gain::Db(0)));
        let far = |sample_pos| Event {
            id: 10,
            sample_pos,
            previous: None,
            state: state.clone(),
        };
        let options = DamfOptions::default();
        let mut w = DamfWriter::create_metadata(&dir, "t", &program, 48_000, &options).unwrap();
        for _ in 0..=MOST_HELD {
            w.push_event(&far(3)).unwrap();
        }
        assert_eq!(w.held.len(), MOST_HELD + 1);
        w.write_frames(std::iter::once(&[][..]), 0).unwrap();
        let e = w.push_event(&far(3)).unwrap_err().to_string();
        let said = "1048577 events wait for the audio already, the first of them for sample 3";
        assert!(e.ends_with(said), "{e}");
        drop(w);
        let mut w = DamfWriter::create(&dir, "t", &program, 48_000, &options).unwrap();
        let rows = |n: usize| std::iter::repeat_n(&[0; 11][..], n);
        w.write_frames(rows(1), 11).unwrap();
        w.push_event(&far(1)).unwrap();
        for _ in 1..MOST_HELD {
            w.push_event(&far(3)).unwrap();
        }
        let e = w.push_event(&far(4)).unwrap_err().to_string();
        let said = "1048576 events wait for the audio already, the first of them for sample 1";
        assert!(e.contains("t.atmos.metadata") && e.ends_with(said), "{e}");
        assert_eq!(w.held.len(), MOST_HELD);
        w.write_frames(rows(1), 11).unwrap();
        w.push_event(&far(4)).unwrap();
        w.push_event(&far(4)).unwrap_err();
        drop(w);
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// What is kept of an event that waits writes what the event would: the
    /// first of an element in full, one that says what the file says not at
    /// all, and a repetition that was asked for each time.
    #[test]
    fn r20_p8_an_event_that_waited_is_written_as_one_that_did_not() {
        let dir = temp("waited");
        let program = one_object();
        let state = |x, ramp| {
            let mut object = object([x, 0.0, 0.0], Gain::Db(0));
            object.ramp = ramp;
            object.size = [x, 0.0, 0.0];
            ElementState::Object(object)
        };
        let (a, b, c) = (state(0.0, 0), state(1.0, 0), state(1.0, 64));
        let event = |sample_pos, previous: Option<&ElementState>, state: &ElementState| Event {
            id: 10,
            sample_pos,
            previous: previous.cloned(),
            state: state.clone(),
        };
        let events = [
            event(0, None, &a),
            event(1, Some(&a), &b),
            // asked for: it repeats the state before it
            event(2, Some(&b), &b),
            // it differs from the state before it, and not from the file
            event(3, Some(&c), &b),
            event(4, Some(&b), &a),
            // the first of an element again
            event(5, None, &a),
        ];
        let written = |name: &str, waits: bool| {
            let options = DamfOptions::default();
            let mut w = DamfWriter::create(&dir, name, &program, 48_000, &options).unwrap();
            let mut frames = || w.write_frames(std::iter::repeat_n(&[0; 11][..], 8), 11);
            if !waits {
                frames().unwrap();
            }
            for event in &events {
                w.push_event(event).unwrap();
            }
            assert_eq!(w.held.len(), if waits { events.len() } else { 0 });
            if waits {
                w.write_frames(std::iter::repeat_n(&[0; 11][..], 8), 11)
                    .unwrap();
            }
            let losses = w.finish().unwrap().losses;
            // of the two at samples 1 and 2: the third says nothing new
            assert_eq!(losses.count(LossKind::SizeAxesCollapsed), 2, "{name}");
            std::fs::read_to_string(dir.join(format!("{name}.atmos.metadata"))).unwrap()
        };
        let at_once = written("one", false);
        assert_eq!(written("two", true), at_once);
        let at: Vec<_> = at_once
            .lines()
            .filter_map(|line| line.trim().strip_prefix("samplePos: "))
            .collect();
        assert_eq!(at, ["0", "1", "2", "4", "5"], "{at_once}");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A state that is not equal to itself, for a number that is none in a
    /// field DAMF does not have, is not a repetition that was asked for: the
    /// file says it already, so it gets no event.
    #[test]
    fn r20_p8_a_state_with_no_number_in_it_is_not_asked_for() {
        let dir = temp("no-number");
        let mut object = object([0.0; 3], Gain::Db(0));
        object.size = [0.5, f32::NAN, 0.5];
        let state = ElementState::Object(object);
        let options = DamfOptions::default();
        for waits in [false, true] {
            let mut w = DamfWriter::create(&dir, "t", &one_object(), 48_000, &options).unwrap();
            let frames = || std::iter::repeat_n(&[0; 11][..], 8);
            if !waits {
                w.write_frames(frames(), 11).unwrap();
            }
            for (sample_pos, previous) in [(0, None), (2, Some(state.clone()))] {
                w.push_event(&Event {
                    id: 10,
                    sample_pos,
                    previous,
                    state: state.clone(),
                })
                .unwrap();
            }
            if waits {
                w.write_frames(frames(), 11).unwrap();
            }
            w.finish().unwrap();
            let said = std::fs::read_to_string(dir.join("t.atmos.metadata")).unwrap();
            let events = said.lines().filter(|l| l.contains("samplePos: "));
            assert_eq!(events.count(), 1, "{waits}: {said}");
        }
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
            sample_pos: 2,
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
            "    samplePos: 2\n    pos: [0.5, 1, 0]\n    gain: -3\n"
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
    /// What YAML reads of `value`, the text after `name: `: the plain and the
    /// quoted forms of one line, by the rules of YAML 1.2 (7.3), written here
    /// apart from what writes them. `None` where it is no such value.
    fn yaml_read(value: &str) -> Option<String> {
        if let Some(rest) = value.strip_prefix('\'') {
            let inner = rest.strip_suffix('\'')?;
            let halves = inner.replace("''", "");
            return (!halves.contains('\'')).then(|| inner.replace("''", "'"));
        }
        if let Some(rest) = value.strip_prefix('"') {
            let mut chars = rest.strip_suffix('"')?.chars();
            let mut read = String::new();
            while let Some(ch) = chars.next() {
                read.push(match ch {
                    '"' => return None,
                    '\\' => match chars.next()? {
                        'u' => {
                            let code: String = chars.by_ref().take(4).collect();
                            char::from_u32(u32::from_str_radix(&code, 16).ok()?)?
                        }
                        ch @ ('"' | '\\') => ch,
                        _ => return None,
                    },
                    ch => ch,
                });
            }
            return Some(read);
        }
        let mut start = value.chars();
        let first = start.next()?;
        let blank_after = start.next().is_none_or(|ch| ch == ' ');
        if ",[]{}#&*!|>%@`".contains(first) || "-?:".contains(first) && blank_after {
            return None;
        }
        // a comment ends it, and blanks around it are not of it
        let plain = value.split(" #").next()?.trim_matches(' ');
        (!plain.contains(": ") && !plain.ends_with(':')).then(|| plain.to_string())
    }

    /// The names in the header read back as they are, whatever they hold, and
    /// one that needs no quotes has none, as before.
    #[test]
    fn r19_p2_the_names_in_the_header_read_back_as_they_are() {
        for (base, quote) in [
            ("film", ""),
            ("Bir Dilim Ekmek", ""),
            (
                "\u{11f}\u{fc}\u{15f}\u{131}\u{f6}\u{e7} \u{130}ZM\u{130}R",
                "",
            ),
            ("film#1", ""),
            ("-film", ""),
            ("film:b", ""),
            ("it's", ""),
            ("5\" reel", ""),
            ("a, [b] {c}", ""),
            ("film #1", "'"),
            (" film", "'"),
            ("#film", "'"),
            ("film: part one", "'"),
            ("film: it's #1", "'"),
            ("- film", "'"),
            ("? film", "'"),
            ("'film'", "'"),
            ("\"film\"", "'"),
            ("%film", "'"),
            ("@film", "'"),
            ("`film", "'"),
            ("&film", "'"),
            ("*film", "'"),
            ("!film", "'"),
            ("|film", "'"),
            (">film", "'"),
            (",film", "'"),
            ("[film]", "'"),
            ("]film", "'"),
            ("{film}", "'"),
            ("}film", "'"),
            ("a\tb", "\""),
            ("a\nb", "\""),
            ("a\u{85}\"\u{2028}", "\""),
            ("\u{feff}film", "\""),
        ] {
            let folder = Path::new("folder # one");
            let names =
                ["", ".metadata", ".audio"].map(|end| folder.join(format!("{base}.atmos{end}")));
            let header = Header {
                before: "before\n".into(),
                after: "after\n".into(),
            };
            // without the audio file, the name that goes with the set
            for files in [&names[..], &names[..2]] {
                let text = header.text(files);
                let lines: Vec<&str> = text.split('\n').collect();
                assert_eq!((lines[0], lines[3], lines.len()), ("before", "after", 5));
                for (line, (field, file)) in lines[1..].iter().zip([
                    ("    metadata: ", format!("{base}.atmos.metadata")),
                    ("    audio: ", format!("{base}.atmos.audio")),
                ]) {
                    let value = line.strip_prefix(field).unwrap();
                    assert_eq!(yaml_read(value), Some(file.clone()), "{value}");
                    if quote.is_empty() {
                        assert_eq!(value, file);
                    } else {
                        assert!(value.starts_with(quote), "{value}");
                    }
                }
            }
        }
        // what no name of a set ends in, and what Windows takes for a folder
        for (text, want) in [
            ("film:", "'film:'"),
            ("film ", "'film '"),
            ("a\\b", "a\\b"),
            ("a\\\n", "\"a\\\\\\u000A\""),
        ] {
            assert_eq!(yaml_text(text), want);
            assert_eq!(yaml_read(want).as_deref(), Some(text));
        }
    }

    /// The set that was at the names is there, byte for byte, until the new
    /// one is whole: while it is written, and after a set that was discarded
    /// or dropped. Of a set without its audio the old audio stays for good.
    #[test]
    fn r19_p2_the_old_set_stays_until_the_new_one_is_whole() {
        let dir = temp("old-set");
        let path = |end: &str| dir.join(format!("t.atmos{end}"));
        let ends = ["", ".metadata", ".audio"];
        let read = || ends.map(|end| std::fs::read(path(end)).unwrap());
        for with_audio in [true, false] {
            for end in ["drop", "discard", "finish"] {
                for end in ends {
                    std::fs::write(path(end), b"old").unwrap();
                }
                let make = if with_audio {
                    DamfWriter::create
                } else {
                    DamfWriter::create_metadata
                };
                let mut w =
                    make(&dir, "t", &one_object(), 48_000, &DamfOptions::default()).unwrap();
                if with_audio {
                    w.write_frame(&[1, 2]).unwrap();
                }
                assert_eq!(w.written_paths().len(), 2 + usize::from(with_audio));
                assert_eq!(read(), [b"old"; 3]);
                match end {
                    "drop" => drop(w),
                    "discard" => assert!(w.discard().is_empty()),
                    _ => {
                        w.finish().unwrap();
                        let new = read().map(|bytes| bytes != b"old");
                        assert_eq!(new, [true, true, with_audio]);
                        let header = std::fs::read_to_string(path("")).unwrap();
                        let names = "    metadata: t.atmos.metadata\n    audio: t.atmos.audio\n";
                        assert!(header.contains(names), "{header}");
                    }
                }
                if end != "finish" {
                    assert_eq!(read(), [b"old"; 3], "{end}");
                }
                assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 3, "{end}");
            }
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }
}

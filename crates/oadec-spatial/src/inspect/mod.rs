//! Checks a finished master, a DAMF set or an ADM BWF file, by itself: its
//! header, its events and its audio against each other, without the stream it
//! was made from.
//!
//! The files are not trusted. They are read as they come and never whole: what
//! is kept is bounded by the limits below, and a file past one of them is
//! refused ([`CheckError::Unsupported`]) rather than half checked. The XML
//! reader opens nothing and knows no entity but the five of XML, and the files
//! of a set are looked for in the folder of its header alone.
//!
//! What is found falls in two classes ([`Class`]), and what no check of a
//! master alone can find is said beside them ([`UNKNOWABLE`]).

mod adm;
mod audio;
mod budget;
mod damf;
mod updates;
mod xml;

use std::collections::BTreeMap;
use std::fs::File;
use std::io::{self, Read, Seek};
use std::path::{Component, Path, PathBuf};

use budget::Budget;

pub use adm::check_adm;
pub use damf::check_damf;
pub use updates::{
    Elements, MAX_GAIN_DB, MAX_PLACE, MAX_RATE, MAX_SAMPLE, Set, Update, is_text, read_updates,
    updates,
};

/// Bytes of an `.atmos` header read.
const MAX_HEADER: u64 = 1 << 20;
/// Bytes of the metadata of a DAMF set, or of an `axml` chunk.
const MAX_METADATA: u64 = 1 << 32;
/// Bytes of a line of a DAMF file.
const MAX_LINE: usize = 4096;
/// Bytes of a tag of an `axml` chunk.
const MAX_TAG: usize = 1 << 16;
/// Bytes kept of the text of an XML element: no value read is as long.
const MAX_TEXT: usize = 256;
/// Elements inside each other, in XML and in YAML.
const MAX_DEPTH: usize = 64;
/// Bytes of an id of an ADM element, and of a value of a DAMF event.
const MAX_ID: usize = 64;
const MAX_VALUE: usize = 256;
/// Fields of an event, and attributes of a tag.
const MAX_FIELDS: usize = 64;
/// Audio channels.
const MAX_CHANNELS: u32 = 1024;
/// Bed channels and objects of a DAMF header, and elements of an ADM graph.
const MAX_ELEMENTS: usize = 1 << 13;
/// References between the elements of an ADM graph.
const MAX_REFERENCES: usize = 1 << 14;
/// Steps from the packs of an ADM graph to their channel formats, all objects
/// together. A file whose packs are not inside each other takes one for each
/// reference of a pack.
const MAX_STEPS: usize = 1 << 19;
/// Fields of an element at one sample.
const MAX_SAMPLE_FIELDS: usize = 256;
/// Bytes held of a DAMF set at one time ([`budget`]): its elements, the fields
/// of their last sample, and what is kept of the events that stand after a
/// later one and of those that change `active`.
const MAX_HELD: usize = 1 << 25;
/// Chunks of an audio file.
const MAX_CHUNKS: usize = 4096;
/// Findings of one rule that are listed. All are counted.
const MAX_LISTED: usize = 20;

/// Whether a finding fails the master.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Class {
    /// The parts of the master contradict each other, or one is missing.
    Error,
    /// The master agrees with itself; the encoder it is for may not take it,
    /// or may read it in another way than was meant.
    Warning,
}

impl Class {
    /// `error` or `warning`.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Error => "error",
            Self::Warning => "warning",
        }
    }
}

macro_rules! rules {
    ($($(#[$doc:meta])* $name:ident $class:ident $id:literal,)*) => {
        /// What is checked.
        #[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
        pub enum Rule {
            $($(#[$doc])* $name,)*
        }

        impl Rule {
            /// Every rule, errors first.
            pub const ALL: &[Self] = &[$(Self::$name),*];

            /// The name reports give the rule.
            #[must_use]
            pub const fn id(self) -> &'static str {
                match self {
                    $(Self::$name => $id,)*
                }
            }

            /// The class of its findings.
            #[must_use]
            pub const fn class(self) -> Class {
                match self {
                    $(Self::$name => Class::$class,)*
                }
            }
        }
    };
}

rules! {
    /// A line, a tag or a chunk that does not read.
    Syntax Error "file.syntax",
    /// A field whose value is not one the field takes, or that is missing.
    Value Error "file.value",
    /// An id given to two elements.
    DuplicateId Error "id.duplicate",
    /// A bed channel or an object without an audio column.
    ColumnMissing Error "column.missing",
    /// DAMF: an audio column that belongs to no bed channel and no object.
    ColumnExtra Error "column.extra",
    /// An object whose first event gives no position, active or not.
    NoPosition Error "object.no_position",
    /// Two values of one field for one element at one sample.
    Conflict Error "event.conflict",
    /// An event or a block at or after the end of the audio.
    BeyondEnd Error "event.beyond_end",
    /// An event of an id the header does not have.
    UnknownId Error "event.unknown_id",
    /// The metadata and the audio have different sample rates.
    RateMismatch Error "rate.mismatch",
    /// The samples are not coded as the format has them.
    AudioFormat Error "audio.format",
    /// A size in the audio file that is not that of what it holds.
    AudioSize Error "audio.size",
    /// Bed channels of a DAMF set in an order the encoder refuses.
    BedOrder Error "bed.order",
    /// ADM: a reference that leads nowhere, or track UIDs that are not those of
    /// the packs of their object.
    Chain Error "adm.chain",
    /// ADM: a block that begins before the one before it ends.
    Overlap Error "adm.overlap",
    /// A bed other than the ten channels of 7.1.2.
    BedNot712 Warning "bed.not_712",
    /// ADM: time between two blocks, or around them, that no block covers.
    Gap Warning "adm.gap",
    /// ADM: an element no programme leads to, or a file without a programme.
    Unreached Warning "adm.unreached",
    /// ADM: an audio column no track UID is on.
    ColumnUnused Warning "column.unused",
    /// ADM: bed channels out of the order of 7.1.2.
    AdmBedOrder Warning "adm.bed_order",
    /// An event after a later one of its element.
    EventOrder Warning "event.order",
    /// An object whose first event is after the start.
    LateStart Warning "object.late_start",
    /// Sound in the audio of an object while its events say it is not active.
    InactiveSound Warning "object.inactive_sound",
    /// A frame rate that is missing or not one the Dolby tools list.
    Fps Warning "fps.unlisted",
    /// A DAMF set without its audio file: nothing was held to the audio.
    AudioAbsent Warning "audio.absent",
    /// A DAMF set with 24-bit samples of the other byte order.
    LittleEndian Warning "audio.little_endian",
    /// ADM: samples that are not the 24-bit integers at 48 kHz of the profile.
    AudioProfile Warning "audio.profile",
    /// ADM: one audio column that two track UIDs take.
    ColumnShared Warning "column.shared",
}

/// What a master cannot show by itself, by name and in a sentence: a file with
/// any of them can have no finding at all.
pub const UNKNOWABLE: [(&str, &str); 3] = [
    (
        "columns.exchanged",
        "audio columns of equal number that were exchanged with each other",
    ),
    (
        "values.intended",
        "positions, gains and times that are valid but not the ones that were meant",
    ),
    (
        "fps.project",
        "whether the frame rate is that of the picture",
    ),
];

/// One thing found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Finding {
    pub rule: Rule,
    /// The file or the chunk it is in: `atmos`, `metadata`, `audio`, `axml`,
    /// `chna` or `wave`.
    pub part: &'static str,
    /// The line in it, from 1.
    pub line: Option<u64>,
    /// The DAMF id, or the ADM id, of the element.
    pub element: Option<String>,
    /// The sample of the event.
    pub sample: Option<u64>,
    pub message: String,
}

impl Finding {
    fn new(rule: Rule, part: &'static str, message: impl Into<String>) -> Self {
        Self {
            rule,
            part,
            line: None,
            element: None,
            sample: None,
            message: message.into(),
        }
    }

    fn line(mut self, line: u64) -> Self {
        self.line = Some(line);
        self
    }

    fn element(mut self, element: impl ToString) -> Self {
        self.element = Some(element.to_string());
        self
    }

    fn sample(mut self, sample: u64) -> Self {
        self.sample = Some(sample);
        self
    }
}

/// The kind of a master.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    Damf,
    Adm,
}

/// What a master was found to be, and what was found wrong with it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Report {
    pub format: Format,
    /// The sample rate of the audio, or of the metadata of a set without it.
    pub sample_rate: Option<u32>,
    /// Audio columns; `None` where there is no audio that reads.
    pub channels: Option<u32>,
    /// Samples of a column.
    pub frames: Option<u64>,
    /// Bed channels, by the names the file has, in its order.
    pub bed: Vec<String>,
    pub objects: usize,
    /// Events of a DAMF set, or the blocks of the objects of an ADM file.
    pub events: u64,
    /// DAMF: the frame rate of the header.
    pub fps: Option<String>,
    /// ADM: ends of blocks that miss the next start by no more than the last
    /// printed digit of the time (10 µs), which is under a sample at 48 kHz.
    /// oadec up to 0.22.0 rounded the start and the length of a block apart
    /// and wrote such ends; they are no fault.
    pub rounded_ends: u64,
    counts: BTreeMap<Rule, u64>,
    listed: Vec<Finding>,
}

impl Report {
    fn new(format: Format) -> Self {
        Self {
            format,
            sample_rate: None,
            channels: None,
            frames: None,
            bed: Vec::new(),
            objects: 0,
            events: 0,
            fps: None,
            rounded_ends: 0,
            counts: BTreeMap::new(),
            listed: Vec::new(),
        }
    }

    fn add(&mut self, finding: Finding) {
        let count = self.counts.entry(finding.rule).or_default();
        *count += 1;
        if *count <= MAX_LISTED as u64 {
            self.listed.push(finding);
        }
    }

    /// Adds findings of `rule`, which has none yet.
    fn add_held(&mut self, rule: Rule, held: Held) {
        if held.count > 0 {
            *self.counts.entry(rule).or_default() += held.count;
            self.listed.extend(held.listed);
        }
    }

    /// The findings of each rule that has any, listed or not.
    #[must_use]
    pub const fn counts(&self) -> &BTreeMap<Rule, u64> {
        &self.counts
    }

    /// The findings listed, the first of each rule, in the order they were
    /// found.
    #[must_use]
    pub fn listed(&self) -> &[Finding] {
        &self.listed
    }

    /// The findings of `class`, listed or not.
    #[must_use]
    pub fn count(&self, class: Class) -> u64 {
        self.counts
            .iter()
            .filter(|(rule, _)| rule.class() == class)
            .map(|(_, n)| n)
            .sum()
    }
}

/// Findings of one rule held back until it is known whether they are any: the
/// first of them, and how many there are.
#[derive(Debug, Default)]
struct Held {
    listed: Vec<Finding>,
    count: u64,
}

impl Held {
    fn add(&mut self, finding: impl FnOnce() -> Finding) {
        self.count += 1;
        if self.listed.len() < MAX_LISTED {
            self.listed.push(finding());
        }
    }
}

/// Why a master was not checked.
#[derive(Debug, thiserror::Error)]
pub enum CheckError {
    #[error("{what}")]
    Io {
        /// What was being done, with the name of the file.
        what: String,
        source: io::Error,
    },
    /// Not a master, or one with a construct or a size that is not read.
    #[error("{0}")]
    Unsupported(String),
}

fn unsupported(words: impl Into<String>) -> CheckError {
    CheckError::Unsupported(words.into())
}

/// `what`, more than `limit` of which are not read.
fn too_many(what: &str, limit: impl std::fmt::Display) -> CheckError {
    unsupported(format!("{what}: more than the {limit} that are read"))
}

/// The error of reading `part` of a master.
fn reading(part: &'static str) -> impl Fn(io::Error) -> CheckError {
    move |source| CheckError::Io {
        what: format!("reading the {part}"),
        source,
    }
}

/// `text` of a file as a message says it: quoted, its control characters
/// escaped, and cut where it is long.
fn quoted(text: &str) -> String {
    let cut: String = text.chars().take(80).collect();
    let more = if cut.len() < text.len() { "..." } else { "" };
    format!("{cut:?}{more}")
}

/// Reads until `buf` is full or the end; the bytes read.
fn read_up_to(from: &mut impl Read, buf: &mut [u8]) -> io::Result<usize> {
    let mut filled = 0;
    while filled < buf.len() {
        match from.read(&mut buf[filled..]) {
            Ok(0) => break,
            Ok(n) => filled += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(filled)
}

/// Checks the master `path` names: the `.atmos` file of a DAMF set or an ADM
/// BWF file, told apart by their first bytes. Nothing is written.
///
/// # Errors
/// Where a file cannot be read, is not a master, or is one this reader does
/// not take: no verdict is given then.
pub fn check(path: &Path) -> Result<Report, CheckError> {
    let mut file = open(path)?;
    let mut start = [0; 12];
    let failed = |source| CheckError::Io {
        what: format!("reading {}", path.display()),
        source,
    };
    let read = read_up_to(&mut file, &mut start).map_err(failed)?;
    file.rewind().map_err(failed)?;
    let start = &start[..read];
    if start.len() == 12
        && matches!(&start[..4], b"RIFF" | b"RF64" | b"BW64")
        && &start[8..] == b"WAVE"
    {
        return check_adm(file);
    }
    if start.starts_with(b"caff") {
        return Err(unsupported(
            "this is the audio of a DAMF set: name its .atmos file",
        ));
    }
    let (header, metadata, audio) = open_set(file, path)?;
    damf::check_set(header, metadata, audio, &mut Budget::new(MAX_HELD))
}

/// Reads the header in `file`, the `.atmos` file at `path`, and opens the
/// other files of its set: the metadata, and the audio where it is there.
fn open_set(file: File, path: &Path) -> Result<(damf::Header, File, Option<File>), CheckError> {
    let header = damf::Header::read(file)?;
    let folder = match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        _ => Path::new("."),
    };
    let named = |name: &Option<String>, key: &str| {
        let name = name.as_deref().filter(|name| !name.is_empty());
        let none = || unsupported(format!("the header names no file as its {key}"));
        beside(folder, name.ok_or_else(none)?)
    };
    let metadata = open(&named(&header.metadata, "metadata")?)?;
    let audio = match named(&header.audio, "audio") {
        Ok(path) => Some(open(&path)?),
        // a set of oadec's own `--metadata-only` has none
        Err(CheckError::Io { source, .. }) if source.kind() == io::ErrorKind::NotFound => None,
        Err(e) => return Err(e),
    };
    Ok((header, metadata, audio))
}

/// Opens a regular file: nothing else is opened, since a pipe would wait.
fn open(path: &Path) -> Result<File, CheckError> {
    let failed = |source| CheckError::Io {
        what: format!("opening {}", path.display()),
        source,
    };
    if !path.metadata().map_err(failed)?.is_file() {
        return Err(unsupported(format!(
            "{} is not a regular file",
            path.display()
        )));
    }
    File::open(path).map_err(failed)
}

/// The file a header names, which has to be under `folder`, links followed.
fn beside(folder: &Path, name: &str) -> Result<PathBuf, CheckError> {
    let outside = || {
        unsupported(format!(
            "the header names {}, which is not in its folder: it is not opened",
            quoted(name)
        ))
    };
    let named = Path::new(name);
    let mut parts = named.components().peekable();
    parts.next_if_eq(&Component::CurDir);
    // a colon is a drive or a data stream on Windows, and no name there
    if parts.peek().is_none()
        || !parts.all(|part| matches!(part, Component::Normal(_)))
        || (cfg!(windows) && name.contains(':'))
    {
        return Err(outside());
    }
    let path = folder.join(named);
    let real = |path: &Path| {
        path.canonicalize().map_err(|source| CheckError::Io {
            what: format!("opening {}", path.display()),
            source,
        })
    };
    if real(&path)?.starts_with(real(folder)?) {
        Ok(path)
    } else {
        Err(outside())
    }
}

#[cfg(test)]
mod tests;

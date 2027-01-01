//! `oadec compare A --metadata B`: where, and by how much, the metadata of the
//! objects differs between two of a stream, a track of a Matroska or
//! MP4 file and a DAMF set (docs/compare-metadata.md).
//!
//! What is held against each other is the value in force at every sample, the
//! ramps included, and not the events that lead to it. Between two events, the
//! end of a ramp and the floor of the gain, everything is linear, so each such
//! stretch is judged as a whole and nothing is sampled.
//!
//! A stream is written as the DAMF metadata `decode --format damf
//! --metadata-only` makes of it, to a folder of its own that goes with the
//! run. The events of both sides are then sorted by time into files there and
//! read side by side: what is held in memory does not grow with the length.

use std::cmp::Reverse;
use std::collections::{BTreeMap, BinaryHeap, VecDeque};
use std::fs::File;
use std::io::{self, BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};

use anyhow::{Context as _, Result, bail, ensure};
use oadec_engine::api::{ObjectOptions, decode_objects};
use oadec_engine::decode::format_duration;
use oadec_engine::integrity::Findings;
use oadec_engine::source::{STDIN, Source};
use oadec_spatial::inspect::{self, CheckError, Elements, Update};
use serde_json::{Value, json};

/// Differences up to these are none: of a coordinate (-1 to 1; the finest step
/// of OAMD is about 0.0065), of the gain in dB, and of the size.
const SAME_POSITION: f64 = 0.001;
const SAME_GAIN_DB: f64 = 0.05;
const SAME_SIZE: f64 = 0.001;
/// Gains below this many dB count as it.
const FLOOR_DB: f64 = -100.0;

/// Seconds a shift is looked for, to either side.
const SHIFT_SECONDS: i64 = 5;
/// Samples an object stays in a state for it to have arrived there.
const STAYS: i64 = 2048;
/// How close two arrivals are to be the same: a coordinate and the size, and
/// the gain in dB.
const NEAR: f64 = 0.05;
const NEAR_DB: f64 = 0.5;
/// What a shift takes: arrivals that match, their share, and by how much the
/// share is above that of any other shift.
const SHIFT_MATCHES: u32 = 8;
const SHIFT_SHARE: f64 = 0.5;
const SHIFT_LEAD: f64 = 0.05;
/// Shifts that are looked at closely.
const SHIFT_CANDIDATES: usize = 64;
/// The difference that a shift leaves, of the one without it.
const SHIFT_LEAVES: f64 = 0.5;

/// Instants at which every object is held to every other: so many, or as many
/// as `MAP_WORK` pairs of objects at an instant allow, and none where that is
/// fewer than `MAP_FEWEST`.
const MAP_INSTANTS: u64 = 8192;
const MAP_WORK: u64 = 1 << 27;
const MAP_FEWEST: u64 = 64;
/// What the present partner of an object is ahead by, and what each change of
/// a better mapping has to gain.
const MAP_PRESENT: f64 = 0.005;
const MAP_GAIN: f64 = 0.02;

/// Events held to be put in the order of time.
const SORTED: usize = 1 << 19;
/// Elements listed as text. JSON has all.
const LISTED: usize = 10;

/// What an event says that is not compared.
const NOT_COMPARED: &str = "snap, elevation, zones, decorrelation, importance, dialog and music, \
     trim bypass, screen and depth factor, head tracking, warp mode and trims, and the sound";

#[derive(Debug, clap::Args)]
pub(crate) struct Args {
    /// Compare the object metadata with that of FILE instead of the sound with
    /// a reference: both are a TrueHD Atmos or E-AC-3 JOC stream, a track of a
    /// Matroska or MP4 file or the .atmos file of a DAMF set. Position, gain,
    /// size and activity are held against each other as they are in force at
    /// every sample, ramps included. An ADM BWF file is refused.
    #[arg(long, value_name = "FILE", conflicts_with_all = [
        "reference", "presentation", "reference_format", "order", "keep_duplicates", "report",
        "reference_skip", "core_only", "no_dither", "no_tpnp", "ecpl_spec", "worst", "programme",
    ])]
    pub(crate) metadata: Option<PathBuf>,
    /// With --metadata: the track of its Matroska or MP4 file, as --track is
    /// that of the first file.
    #[arg(
        long,
        value_name = "N",
        requires = "metadata",
        value_parser = clap::value_parser!(u64).range(1..)
    )]
    metadata_track: Option<u64>,
    /// With --metadata: object A of the first file is object B of the other,
    /// or none of them, by the ids of a DAMF set (the first object of a stream
    /// is 10): 10=11,11=10 or 12=none. The objects that are not named go by
    /// their order, as all do without it.
    #[arg(
        long,
        value_name = "A=B",
        requires = "metadata",
        value_delimiter = ',',
        value_parser = map_entry
    )]
    map: Vec<(u32, Option<u32>)>,
    /// With --metadata: hold sample T of the first file against sample
    /// T + SAMPLES of the other. A shift that is found is said, and never
    /// applied unasked.
    #[arg(
        long,
        value_name = "SAMPLES",
        requires = "metadata",
        allow_negative_numbers = true,
        value_parser = clap::value_parser!(i64).range(-(1 << 40)..=1 << 40)
    )]
    offset: Option<i64>,
    /// With --metadata: machine-readable JSON instead of text.
    #[arg(long, requires = "metadata")]
    pub(crate) json: bool,
}

fn map_entry(text: &str) -> Result<(u32, Option<u32>), String> {
    let id = |text: &str| {
        text.parse::<u32>()
            .map_err(|_| format!("{text:?} is no id of an object"))
    };
    let (a, b) = text.split_once('=').ok_or("an entry is A=B or A=none")?;
    Ok((id(a)?, if b == "none" { None } else { Some(id(b)?) }))
}

/// A folder of the run's own, removed with what is in it.
struct Folder(PathBuf);

impl Folder {
    fn new() -> io::Result<Self> {
        static MADE: AtomicU32 = AtomicU32::new(0);
        loop {
            let n = MADE.fetch_add(1, Ordering::Relaxed);
            let name = format!("oadec-compare-{}-{n}", std::process::id());
            let path = std::env::temp_dir().join(name);
            match std::fs::create_dir(&path) {
                Ok(()) => return Ok(Self(path)),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists && n < 1000 => {}
                Err(e) => return Err(e),
            }
        }
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// One side of the comparison.
struct Side {
    name: String,
    kind: &'static str,
    rate: u32,
    /// Samples of the programme; `None` for a set without its audio.
    length: Option<u64>,
    elements: Elements,
    events: u64,
    /// The sample of the last event.
    latest: u64,
    /// The end of the last ramp.
    last: u64,
    /// The events in the order of time.
    sorted: PathBuf,
    /// What is wrong with the stream, and then with the file it is in.
    faults: Vec<String>,
    /// How many of them are of the stream.
    of_stream: usize,
    /// What else is to be known of it.
    remarks: Vec<String>,
}

impl Side {
    /// Reads `file`, of a file with tracks the track `track`; its events go to
    /// `folder` under `tag`.
    fn read(
        file: &Path,
        track: Option<u64>,
        tag: &str,
        folder: &Folder,
        source: impl FnOnce() -> Result<Source>,
    ) -> Result<Self> {
        let shown = file.display();
        let mut head = Vec::new();
        if file.as_os_str() != STDIN {
            let open = File::open(file).with_context(|| format!("opening {shown}"))?;
            if open.metadata().is_ok_and(|of| of.is_file()) {
                open.take(4096).read_to_end(&mut head)?;
            }
        }
        let wave = head.get(8..12) == Some(b"WAVE")
            && (head.starts_with(b"RIFF")
                || head.starts_with(b"RF64")
                || head.starts_with(b"BW64"));
        ensure!(
            !wave,
            "{shown} is a WAVE or ADM BWF file: --metadata compares streams and DAMF sets, and \
             reads no ADM"
        );
        ensure!(
            !head.starts_with(b"caff"),
            "{shown} is the audio of a DAMF set: name its .atmos file"
        );
        if inspect::is_text(&head) {
            ensure!(
                track.is_none(),
                "{shown} is no Matroska or MP4 file, so it has no track to name"
            );
            return Self::set(file, shown.to_string(), "damf", tag, folder);
        }
        let source = source()?;
        let base = folder.0.join(format!("stream-{tag}"));
        let options = ObjectOptions {
            metadata_only: true,
            ..ObjectOptions::default()
        };
        let name = source.name().to_owned();
        // what the decode remarks is of a delivery, which this is not
        let written = decode_objects(&source, &base, &options, &mut io::sink())
            .with_context(|| format!("reading the object metadata of {name}"))?;
        let findings = written.findings()?;
        // those of the file it is a track of come last among them
        let mut of_file = Findings::default();
        if let Some(track) = source.track() {
            track.note(&mut of_file);
        }
        let of_stream = findings.entries().len() - of_file.entries().len();
        // the set of a stream that is cut short has another name
        let delivery = source.record().delivery();
        let atmos = (delivery.files.iter())
            .map(|file| &file.path)
            .find(|path| path.extension().is_some_and(|e| e == "atmos"))
            .with_context(|| format!("{name} has no object metadata"))?;
        let mut side = Self::set(atmos, name, "stream", tag, folder)?;
        side.length = Some(delivery.samples);
        side.faults = findings.entries().to_vec();
        side.of_stream = of_stream;
        if findings.missing_count() > 0 {
            side.remarks.push(format!(
                "{} parts are missing from the stream, and what follows them is early",
                findings.missing_count()
            ));
        }
        Ok(side)
    }

    /// Reads the DAMF set of `atmos`.
    fn set(
        atmos: &Path,
        name: String,
        kind: &'static str,
        tag: &str,
        folder: &Folder,
    ) -> Result<Self> {
        let sorted = folder.0.join(format!("events-{tag}"));
        let made =
            File::create_new(&sorted).with_context(|| format!("creating {}", sorted.display()))?;
        let mut sort = Sort::new(BufWriter::new(made), SORTED);
        let read = inspect::updates(atmos, |_, update| sort.take(update));
        let read = read.and_then(|set| Ok((set, sort.finish()?)));
        let (set, sorted_as) = read.with_context(|| format!("reading {name}"))?;
        Ok(Self {
            name,
            kind,
            rate: set.sample_rate,
            length: set.samples,
            elements: set.elements,
            events: sorted_as.events,
            latest: sorted_as.latest,
            last: sorted_as.last,
            sorted,
            faults: Vec::new(),
            of_stream: 0,
            remarks: Vec::new(),
        })
    }

    fn to_json(&self) -> Value {
        json!({
            "file": self.name,
            "kind": self.kind,
            "samples": self.length,
            "bed": self.elements.bed.iter().map(|(_, name)| name).collect::<Vec<_>>(),
            "objects": self.elements.objects,
            "events": self.events,
            "faults": self.faults,
        })
    }
}

/// An event in the order of time, and of the file at one sample.
struct Queued(u64, u64, Update);

impl Ord for Queued {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        (self.0, self.1).cmp(&(other.0, other.1))
    }
}

impl PartialOrd for Queued {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl PartialEq for Queued {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other).is_eq()
    }
}

impl Eq for Queued {}

/// What the events of an element have come to in the order of time.
#[derive(Default)]
struct Latest {
    /// What those of its latest sample give together.
    given: Update,
    /// The `rampLength` in force: an event that has none leaves it.
    ramp: u32,
}

impl Latest {
    fn take(&mut self, update: &Update) -> Result<(), CheckError> {
        if self.given.sample != update.sample {
            self.given = Update {
                sample: update.sample,
                ..Update::default()
            };
        }
        self.ramp = update.ramp.unwrap_or(self.ramp);
        let given = &mut self.given;
        let twice = [
            two_of("pos", &mut given.pos, update.pos),
            two_of("active", &mut given.active, update.active),
            two_of("gain", &mut given.gain, update.gain),
            two_of("size", &mut given.size, update.size),
            two_of("rampLength", &mut given.ramp, update.ramp),
        ];
        if let Some((field, values)) = twice.into_iter().flatten().next() {
            return Err(CheckError::Unsupported(format!(
                "event.conflict: {field} of element {} is both {values} at sample {}; `oadec \
                 master-check` lists what is wrong with a set",
                update.id, update.sample
            )));
        }
        if self.end() >= inspect::MAX_SAMPLE {
            return Err(CheckError::Unsupported(format!(
                "the ramp of element {} from sample {} ends at 2^48 samples or later",
                update.id, update.sample
            )));
        }
        Ok(())
    }

    /// Where the latest ramp ends.
    fn end(&self) -> u64 {
        self.given.sample.saturating_add(self.ramp.into())
    }
}

/// Puts what an event gives `field` to what those of the same sample gave it;
/// the two where they are not one.
fn two_of<T: Copy + PartialEq + std::fmt::Debug>(
    field: &'static str,
    held: &mut Option<T>,
    new: Option<T>,
) -> Option<(&'static str, String)> {
    let new = new?;
    let old = held.replace(new).filter(|old| *old != new)?;
    Some((field, format!("{old:?} and {new:?}")))
}

/// Puts events in the order of time, `room` of them held at once.
struct Sort<W: Write> {
    to: W,
    room: usize,
    held: BinaryHeap<Reverse<Queued>>,
    taken: u64,
    written: u64,
    elements: BTreeMap<u32, Latest>,
}

/// What [`Sort`] has seen of the events once they are all written.
#[derive(Debug, PartialEq)]
struct Sorted {
    events: u64,
    /// The sample of the last, and the end of the last ramp.
    latest: u64,
    last: u64,
}

/// Bytes of an event in a sorted file.
const EVENT: usize = 60;

impl<W: Write> Sort<W> {
    fn new(to: W, room: usize) -> Self {
        Self {
            to,
            room,
            held: BinaryHeap::with_capacity(room + 1),
            taken: 0,
            written: 0,
            elements: BTreeMap::new(),
        }
    }

    fn take(&mut self, update: Update) -> Result<(), CheckError> {
        if update.sample < self.written {
            return Err(CheckError::Unsupported(format!(
                "an event of sample {} stands more than {} events after a later one: the set is \
                 too far out of the order of time",
                update.sample, self.room
            )));
        }
        self.held
            .push(Reverse(Queued(update.sample, self.taken, update)));
        self.taken += 1;
        if self.held.len() > self.room {
            self.put()?;
        }
        Ok(())
    }

    fn put(&mut self) -> Result<bool, CheckError> {
        let Some(Reverse(Queued(sample, _, update))) = self.held.pop() else {
            return Ok(false);
        };
        self.written = sample;
        self.elements.entry(update.id).or_default().take(&update)?;
        self.to.write_all(&packed(&update)).map_err(unwritten)?;
        Ok(true)
    }

    fn finish(mut self) -> Result<Sorted, CheckError> {
        while self.put()? {}
        self.to.flush().map_err(unwritten)?;
        Ok(Sorted {
            events: self.taken,
            latest: self.written,
            last: (self.elements.values().map(Latest::end).max()).unwrap_or_default(),
        })
    }
}

fn unwritten(source: io::Error) -> CheckError {
    CheckError::Io {
        what: "writing the sorted events".into(),
        source,
    }
}

fn packed(update: &Update) -> [u8; EVENT] {
    let given = [
        update.active.is_some(),
        update.active == Some(true),
        update.pos.is_some(),
        update.gain.is_some(),
        update.size.is_some(),
        update.ramp.is_some(),
    ];
    let given = given
        .iter()
        .rev()
        .fold(0, |all, &on| all << 1 | u32::from(on));
    let mut out = [0; EVENT];
    out[..8].copy_from_slice(&update.sample.to_le_bytes());
    out[8..12].copy_from_slice(&update.id.to_le_bytes());
    out[12..16].copy_from_slice(&given.to_le_bytes());
    out[16..20].copy_from_slice(&update.ramp.unwrap_or_default().to_le_bytes());
    let [x, y, z] = update.pos.unwrap_or_default();
    let (gain, size) = (
        update.gain.unwrap_or_default(),
        update.size.unwrap_or_default(),
    );
    let numbers = out[20..].as_chunks_mut::<8>().0;
    for (to, number) in numbers.iter_mut().zip([x, y, z, gain, size]) {
        to.copy_from_slice(&number.to_le_bytes());
    }
    out
}

fn unpacked(from: &[u8; EVENT]) -> Update {
    let word = |at: usize| u32::from_le_bytes(from[at..at + 4].try_into().expect("four bytes"));
    let long = |at: usize| from[at..at + 8].try_into().expect("eight bytes");
    let number = |k: usize| f64::from_le_bytes(long(20 + 8 * k));
    let given = |bit: u32| word(12) >> bit & 1 == 1;
    Update {
        id: word(8),
        sample: u64::from_le_bytes(long(0)),
        active: given(0).then(|| given(1)),
        pos: given(2).then(|| [number(0), number(1), number(2)]),
        gain: given(3).then(|| number(3)),
        size: given(4).then(|| number(4)),
        ramp: given(5).then(|| word(16)),
    }
}

/// The events of a side, read back in the order of time.
struct Events {
    from: BufReader<File>,
    next: Option<Update>,
}

impl Events {
    fn of(side: &Side) -> io::Result<Self> {
        let mut events = Self {
            from: BufReader::with_capacity(1 << 16, File::open(&side.sorted)?),
            next: None,
        };
        events.advance()?;
        Ok(events)
    }

    fn advance(&mut self) -> io::Result<()> {
        let mut bytes = [0; EVENT];
        self.next = match self.from.read_exact(&mut bytes) {
            Ok(()) => Some(unpacked(&bytes)),
            Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => None,
            Err(e) => return Err(e),
        };
        Ok(())
    }
}

/// What is linear in time: the position, the size and the gain as a factor.
type Values = [f64; 5];
const SIZE: usize = 3;
const GAIN: usize = 4;

fn factor(db: f64) -> f64 {
    10f64.powf(db / 20.0)
}

fn decibels(factor: f64) -> f64 {
    20.0 * factor.log10()
}

/// The state of an element: an event moves it from where it is to the values
/// of the event, over the ramp in force; the first of an element takes effect
/// at once (docs/render.md).
#[derive(Debug, Clone)]
struct Track {
    /// Something says what the state is. A bed channel without an event is
    /// open at 0 dB.
    known: bool,
    /// The sample of the first event.
    begun: Option<i64>,
    /// An event gave a position.
    placed: bool,
    at: i64,
    ramp: i64,
    from: Values,
    to: Values,
    active: bool,
}

impl Track {
    /// An element of a side whose first sample is `start`.
    fn new(bed: bool, start: i64) -> Self {
        let open = [0.0, 0.0, 0.0, 0.0, 1.0];
        Self {
            known: bed,
            begun: bed.then_some(start),
            placed: bed,
            at: start,
            ramp: 0,
            from: open,
            to: open,
            active: true,
        }
    }

    fn value(&self, t: i64) -> Values {
        let done = t - self.at;
        if done >= self.ramp {
            return self.to;
        }
        if done <= 0 {
            return self.from;
        }
        let part = done as f64 / self.ramp as f64;
        std::array::from_fn(|k| self.from[k] + (self.to[k] - self.from[k]) * part)
    }

    /// Takes an event at `t`, no earlier than the one before it.
    fn take(&mut self, update: &Update, t: i64) {
        // of several at one sample, all move it from where it was
        if self.begun.is_none() || self.at != t {
            self.from = self.value(t);
        }
        if let Some(pos) = update.pos {
            self.to[..SIZE].copy_from_slice(&pos);
            self.placed = true;
        }
        if let Some(size) = update.size {
            self.to[SIZE] = size;
        }
        if let Some(gain) = update.gain {
            self.to[GAIN] = factor(gain);
        }
        self.active = update.active.unwrap_or(self.active);
        self.ramp = update.ramp.map_or(self.ramp, i64::from);
        (self.known, self.at) = (true, t);
        if *self.begun.get_or_insert(t) == t {
            self.from = self.to;
        }
    }
}

/// The part of `0..=m` in which `u`, linear from `u.0` to `u.1`, is no more
/// than `limit`.
fn at_most(u: (f64, f64), limit: f64, m: f64) -> (f64, f64) {
    match (u.0 <= limit, u.1 <= limit) {
        (true, true) => (0.0, m),
        (false, false) => (1.0, 0.0),
        (first, _) => {
            let cross = m * ((limit - u.0) / (u.1 - u.0)).clamp(0.0, 1.0);
            if first { (0.0, cross) } else { (cross, m) }
        }
    }
}

const fn both(a: (f64, f64), b: (f64, f64)) -> (f64, f64) {
    (a.0.max(b.0), a.1.min(b.1))
}

/// How many whole numbers `within` holds.
fn whole((from, to): (f64, f64)) -> i64 {
    // a crossing at a whole number is not missed for its last bit
    const BIT: f64 = 1e-7;
    ((to + BIT).floor() as i64 - (from - BIT).ceil() as i64 + 1).max(0)
}

/// The mean over a stretch of the largest of `d` without its sign, each linear
/// from its first to its second value.
fn mean_of_largest(d: &[(f64, f64)]) -> f64 {
    let at = |p: f64| {
        let one = |&(u, v): &(f64, f64)| (u + (v - u) * p).abs();
        d.iter().map(one).fold(0.0, f64::max)
    };
    // the largest bends only where two of the lines, or one and zero, meet
    let mut bends = vec![0.0, 1.0];
    let mut meet = |u: f64, v: f64| {
        if u * v < 0.0 {
            bends.push(u / (u - v));
        }
    };
    for (k, a) in d.iter().enumerate() {
        meet(a.0, a.1);
        for b in &d[k + 1..] {
            meet(a.0 - b.0, a.1 - b.1);
            meet(a.0 + b.0, a.1 + b.1);
        }
    }
    bends.sort_unstable_by(f64::total_cmp);
    let part = |p: &[f64]| (p[1] - p[0]) * (at(p[0]) + at(p[1])) / 2.0;
    bends.windows(2).map(part).sum()
}

/// The mean of the logarithm of what is linear from `u` to `v`, both above 0.
fn mean_log(u: f64, v: f64) -> f64 {
    if (v - u).abs() < 1e-6 * u {
        return f64::midpoint(u, v).ln();
    }
    (v * v.ln() - u * u.ln()) / (v - u) - 1.0
}

/// The mean of the difference in dB of two gains above 0, each linear.
fn mean_decibels(a: (f64, f64), b: (f64, f64)) -> f64 {
    let logs = |a: (f64, f64), b: (f64, f64)| (mean_log(a.0, a.1) - mean_log(b.0, b.1)).abs();
    let (d0, d1) = (a.0 - b.0, a.1 - b.1);
    let mean = if d0 * d1 < 0.0 {
        let p = d0 / (d0 - d1);
        let cross = a.0 + (a.1 - a.0) * p;
        p * logs((a.0, cross), (b.0, cross)) + (1.0 - p) * logs((cross, a.1), (cross, b.1))
    } else {
        logs(a, b)
    };
    mean * 20.0 / std::f64::consts::LN_10
}

/// The difference of one field of a pair over the time compared.
#[derive(Debug, Clone, Copy, Default)]
struct Differs {
    /// Samples at which it is more than the least that counts.
    samples: i64,
    sum: f64,
    largest: f64,
    at: i64,
    values: (Values, Values),
}

impl Differs {
    /// Adds a stretch of `n` samples from `t`: `mean` is that of the
    /// difference, `ends` the difference at its first and last sample, where
    /// it is largest, and the values there; `same` is the part without one.
    fn add(
        &mut self,
        t: i64,
        n: i64,
        mean: f64,
        ends: [(f64, (Values, Values)); 2],
        same: (f64, f64),
    ) {
        self.samples += n - whole(same).min(n);
        self.sum += mean * n as f64;
        for ((largest, values), at) in ends.into_iter().zip([t, t + n - 1]) {
            if largest > self.largest {
                (self.largest, self.values, self.at) = (largest, values, at);
            }
        }
    }
}

/// An element of A and the one of B it is held against.
struct Pair {
    a: usize,
    b: usize,
    /// Compared up to here.
    done: i64,
    position: Differs,
    gain: Differs,
    size: Differs,
    /// Samples at which one alone is active, and the first of them.
    activity: (i64, i64),
    /// Samples at which one alone has metadata, and the first of them.
    alone: (i64, i64),
    /// Samples at which anything differs.
    any: i64,
}

impl Pair {
    fn new(a: usize, b: usize, start: i64) -> Self {
        Self {
            a,
            b,
            done: start,
            position: Differs::default(),
            gain: Differs::default(),
            size: Differs::default(),
            activity: (0, 0),
            alone: (0, 0),
            any: 0,
        }
    }

    /// Compares the two up to `end`, where one of them has its next event.
    fn advance(&mut self, a: &Track, b: &Track, end: i64) {
        if a.known != b.known && self.done < end {
            note(&mut self.alone, self.done, end);
            self.any += end - self.done;
            self.done = end;
        }
        if !a.known {
            self.done = self.done.max(end);
        }
        while self.done < end {
            let t = self.done;
            let mut next = end;
            for track in [a, b] {
                let ramp = track.at + track.ramp;
                if ramp > t {
                    next = next.min(ramp);
                    let floor = factor(FLOOR_DB);
                    let gain = (track.from[GAIN], track.to[GAIN]);
                    if (gain.0 < floor) != (gain.1 < floor) {
                        let part = (floor - gain.0) / (gain.1 - gain.0);
                        let cross = track.at + (track.ramp as f64 * part).ceil() as i64;
                        next = if cross > t { next.min(cross) } else { next };
                    }
                }
            }
            self.stretch(a, b, t, next - t);
            self.done = next;
        }
    }

    /// Compares `n` samples from `t`, over which all is linear.
    fn stretch(&mut self, a: &Track, b: &Track, t: i64, n: i64) {
        let first = (a.value(t), b.value(t));
        let last = (a.value(t + n - 1), b.value(t + n - 1));
        let m = (n - 1) as f64;
        let mut same = (0.0, m);
        if a.active != b.active {
            note(&mut self.activity, t, t + n);
            same = (1.0, 0.0);
        }
        if first.0 == first.1 && last.0 == last.1 {
            self.any += n - whole(same).min(n);
            return;
        }
        let of = |k: usize| (first.0[k] - first.1[k], last.0[k] - last.1[k]);
        for (field, keys, limit) in [
            (&mut self.position, 0..SIZE, SAME_POSITION),
            (&mut self.size, SIZE..GAIN, SAME_SIZE),
        ] {
            let d: Vec<_> = keys.map(of).collect();
            let within = d.iter().fold((0.0, m), |all, &(u, v)| {
                let below = at_most((u, v), limit, m);
                both(all, both(below, at_most((-u, -v), limit, m)))
            });
            let largest =
                |end: fn(&(f64, f64)) -> f64| d.iter().map(|d| end(d).abs()).fold(0.0, f64::max);
            let ends = [(largest(|d| d.0), first), (largest(|d| d.1), last)];
            field.add(t, n, mean_of_largest(&d), ends, within);
            same = both(same, within);
        }
        let floored = |values: &Values| values[GAIN].max(factor(FLOOR_DB));
        let gain_a = (floored(&first.0), floored(&last.0));
        let gain_b = (floored(&first.1), floored(&last.1));
        // the ratio of two that are linear is largest at an end
        let apart = |a: f64, b: f64| decibels(a / b).abs();
        let most = factor(SAME_GAIN_DB);
        let over =
            |u: (f64, f64), v: (f64, f64)| at_most((u.0 - most * v.0, u.1 - most * v.1), 0.0, m);
        let within = both(over(gain_a, gain_b), over(gain_b, gain_a));
        let ends = [
            (apart(gain_a.0, gain_b.0), first),
            (apart(gain_a.1, gain_b.1), last),
        ];
        self.gain
            .add(t, n, mean_decibels(gain_a, gain_b), ends, within);
        same = both(same, within);
        self.any += n - whole(same).min(n);
    }
}

fn note(held: &mut (i64, i64), from: i64, to: i64) {
    if held.0 == 0 {
        held.1 = from;
    }
    held.0 += to - from;
}

/// A state an element went to.
#[derive(Debug, Clone, Copy)]
struct Place {
    /// The event that sent it there.
    sent: i64,
    /// The end of the ramp, where it is there.
    since: i64,
    values: Values,
    active: bool,
    /// The arrival is counted, or is none: the element began there.
    counted: bool,
}

impl Place {
    fn is_near(&self, values: &Values, active: bool) -> bool {
        let floored = |values: &Values| values[GAIN].max(factor(FLOOR_DB));
        let apart = |k: usize| (self.values[k] - values[k]).abs();
        self.active == active
            && (0..GAIN).all(|k| apart(k) <= NEAR)
            && decibels(floored(&self.values) / floored(values)).abs() <= NEAR_DB
    }
}

/// The arrivals of one side.
struct Arrivals {
    /// The state each element is in.
    places: Vec<Option<Place>>,
    /// By pair, those an arrival of the other side can still match.
    recent: Vec<VecDeque<Place>>,
    total: u64,
    /// Those that may be outside what the two sides share under a shift.
    edges: Vec<i64>,
    sure: u32,
}

/// Which shift between the sides brings the most arrivals together.
struct Shifts {
    reach: i64,
    /// The span of each side.
    spans: [(i64, i64); 2],
    /// The elements of each pair.
    pairs: Vec<[usize; 2]>,
    sides: [Arrivals; 2],
    /// Arrivals that match, by shift from `-reach`.
    matched: Vec<u32>,
}

/// What is known of a constant shift.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Shift {
    /// B is later by so many samples: arrivals that match, and their share.
    Found(i64, u32, f64),
    /// Too few arrivals for one.
    Still,
    /// Other shifts fit as well: the one that brings the most together.
    Repeats(i64, u32, f64),
    /// The best one, and what it brings together.
    NoOne(i64, u32, f64),
}

impl Shifts {
    fn new(
        reach: i64,
        spans: [(i64, i64); 2],
        elements: [usize; 2],
        pairs: Vec<[usize; 2]>,
    ) -> Self {
        let side = |elements| Arrivals {
            places: vec![None; elements],
            recent: vec![VecDeque::new(); pairs.len()],
            total: 0,
            edges: Vec::new(),
            sure: 0,
        };
        Self {
            reach,
            spans,
            sides: elements.map(side),
            pairs,
            matched: vec![0; 2 * reach as usize + 1],
        }
    }

    /// Element `element` of side `side`, in `pair`, is told to go to the state
    /// of `track` at `t`.
    fn event(&mut self, side: usize, element: usize, pair: usize, track: &Track, t: i64) {
        let new = Place {
            sent: t,
            since: t + track.ramp,
            values: track.to,
            active: track.active,
            counted: false,
        };
        let place = &mut self.sides[side].places[element];
        match place {
            None => {
                *place = Some(Place {
                    counted: true,
                    ..new
                })
            }
            // of several at one sample, the last counts
            Some(place) if place.sent == t => {
                *place = Place {
                    counted: place.counted,
                    ..new
                }
            }
            Some(place) if place.is_near(&new.values, new.active) => {
                // on the way there still, and there when this ramp ends
                if t <= place.since && !place.counted && track.from != track.to {
                    place.since = new.since;
                }
            }
            Some(_) => {
                self.settle(side, pair, t);
                self.sides[side].places[element] = Some(new);
                self.forget(pair, t);
            }
        }
    }

    /// Counts the arrival at the place that the element of `side` in `pair` is
    /// in, if by `t` it is there and has stayed.
    fn settle(&mut self, side: usize, pair: usize, t: i64) {
        let element = self.pairs[pair][side];
        let Some(place) = &mut self.sides[side].places[element] else {
            return;
        };
        // on the way there still, or not there for long
        if place.counted || t - place.since < STAYS {
            return;
        }
        place.counted = true;
        let (place, since) = (*place, place.since);
        let (from, to) = self.spans[side];
        if since < from || since >= to {
            return;
        }
        let other = &self.sides[1 - side].recent[pair];
        for near in other
            .iter()
            .filter(|p| p.is_near(&place.values, place.active))
        {
            let shift = if side == 1 {
                since - near.since
            } else {
                near.since - since
            };
            if let Ok(at) = usize::try_from(shift + self.reach)
                && let Some(count) = self.matched.get_mut(at)
            {
                *count += 1;
            }
        }
        // what the other side spans, moved by any shift
        let (from, to) = self.spans[1 - side];
        let own = &mut self.sides[side];
        own.recent[pair].push_back(place);
        own.total += 1;
        if since >= from + self.reach && since < to - self.reach {
            own.sure += 1;
        } else if since >= from - self.reach && since < to + self.reach {
            own.edges.push(since);
        }
    }

    /// Drops the arrivals in `pair` that none to come can match. Once what
    /// both elements have come to before `t` is counted, any other arrival is
    /// later than `t - STAYS`.
    fn forget(&mut self, pair: usize, t: i64) {
        for side in [0, 1] {
            self.settle(side, pair, t - 1);
        }
        let oldest = t - STAYS - self.reach;
        for side in &mut self.sides {
            let recent = &mut side.recent[pair];
            while recent.front().is_some_and(|place| place.since < oldest) {
                recent.pop_front();
            }
        }
    }

    /// The end of both: what an element is in then, it stays in.
    fn finish(mut self) -> Shift {
        for pair in 0..self.pairs.len() {
            for side in [0, 1] {
                self.settle(side, pair, self.spans[side].1);
            }
        }
        if self
            .sides
            .iter()
            .any(|side| side.total < u64::from(SHIFT_MATCHES))
        {
            return Shift::Still;
        }
        let shared = |side: usize, shift: i64| {
            let (from, to) = self.spans[1 - side];
            let own = &self.sides[side];
            let inside = own
                .edges
                .iter()
                .filter(|&&t| (from..to).contains(&(t + shift)));
            own.sure + inside.count() as u32
        };
        let share = |shift: i64, matched: u32| {
            let all = shared(0, shift) + shared(1, -shift);
            f64::from(matched) / f64::from(all.saturating_sub(matched).max(1))
        };
        let shifts = self.matched.iter().enumerate().filter(|(_, n)| **n > 0);
        let mut best: Vec<_> = shifts.map(|(k, &n)| (k as i64 - self.reach, n)).collect();
        // of those that bring as many together the least, whatever --offset is
        let offset = self.spans[0].0 - self.spans[1].0;
        best.sort_unstable_by_key(|&(shift, n)| (Reverse(n), (offset + shift).abs(), shift));
        best.truncate(SHIFT_CANDIDATES);
        let mut best: Vec<_> = best.iter().map(|&(s, n)| (s, n, share(s, n))).collect();
        let most = best.first().copied();
        best.sort_by(|a, b| b.2.total_cmp(&a.2));
        let (Some(&(shift, matched, of)), Some(most)) = (best.first(), most) else {
            return Shift::NoOne(0, 0, 0.0);
        };
        if matched < SHIFT_MATCHES || of < SHIFT_SHARE {
            Shift::NoOne(shift, matched, of)
        } else if best.get(1).is_some_and(|next| of - next.2 < SHIFT_LEAD) {
            Shift::Repeats(most.0, most.1, most.2)
        } else {
            Shift::Found(shift, matched, of)
        }
    }
}

/// How far each object of A is from each of B, on average over instants of the
/// time compared.
struct Grid {
    step: i64,
    next: i64,
    objects: [std::ops::Range<usize>; 2],
    apart: Vec<f64>,
    instants: u32,
}

/// How many instants of `span` samples `pairs` pairs of objects are looked at
/// in, and every how many samples; `None` where that would be too few.
fn instants(span: u64, pairs: u64) -> Option<i64> {
    let most = MAP_INSTANTS.min(MAP_WORK / pairs.max(1));
    (most >= MAP_FEWEST).then(|| span.div_ceil(most).max(1) as i64)
}

impl Grid {
    /// Looks at every instant before `t`, up to which the tracks hold.
    fn advance(&mut self, tracks: &[Vec<Track>; 2], t: i64) {
        while self.next < t {
            let at = |side: usize| {
                let of = tracks[side][self.objects[side].clone()].iter();
                let state =
                    |track: &Track| track.known.then(|| (track.value(self.next), track.active));
                of.map(state).collect::<Vec<_>>()
            };
            let (a, b) = (at(0), at(1));
            let pairs = a.iter().flat_map(|a| b.iter().map(move |b| (a, b)));
            for (apart, pair) in self.apart.iter_mut().zip(pairs) {
                *apart += match pair {
                    (Some((a, on)), Some((b, other))) => {
                        let far = |keys: std::ops::Range<usize>| {
                            keys.map(|k| (a[k] - b[k]).abs())
                                .fold(0.0, f64::max)
                                .min(1.0)
                        };
                        far(0..SIZE) + far(GAIN..GAIN + 1) + f64::from(u8::from(on != other))
                    }
                    (None, None) => 0.0,
                    _ => 1.0,
                };
            }
            self.instants += 1;
            self.next += self.step;
        }
    }

    /// A mapping that fits much better than `present`, the partner of each
    /// object of A by its place among the objects of B.
    fn better(self, present: &[Option<usize>]) -> Option<Vec<Option<usize>>> {
        let width = self.objects[1].len();
        let apart =
            |a: usize, b: usize| self.apart[a * width + b] / f64::from(self.instants.max(1));
        let mut all: Vec<_> = (0..present.len())
            .flat_map(|a| (0..width).map(move |b| (a, b)))
            .map(|(a, b)| {
                let ahead = if present[a] == Some(b) {
                    MAP_PRESENT
                } else {
                    0.0
                };
                (apart(a, b) - ahead, a, b)
            })
            .collect();
        all.sort_by(|p, q| p.0.total_cmp(&q.0).then((p.1, p.2).cmp(&(q.1, q.2))));
        let mut found = vec![None; present.len()];
        let mut taken = vec![false; width];
        for (_, a, b) in all {
            if found[a].is_none() && !taken[b] {
                (found[a], taken[b]) = (Some(b), true);
            }
        }
        let cost = |map: &[Option<usize>]| -> f64 {
            let of = |(a, b): (usize, &Option<usize>)| b.map(|b| apart(a, b));
            map.iter().enumerate().filter_map(of).sum()
        };
        let changed = found.iter().zip(present).filter(|(f, p)| f != p).count();
        let (now, then) = (cost(present), cost(&found));
        // a mapping that leaves objects of both sides out costs nothing for them
        let as_many = |map: &[Option<usize>]| map.iter().flatten().count();
        (changed > 0
            && as_many(&found) == as_many(present)
            && then <= now / 2.0
            && now - then >= MAP_GAIN * changed as f64)
            .then_some(found)
    }
}

/// Which element of B each element of A is held against.
struct Pairing {
    /// Bed channels first, then objects, by their place in the lists.
    pairs: Vec<(usize, usize)>,
    /// The partner of each object of A among the objects of B.
    objects: Vec<Option<usize>>,
}

/// The partners of the objects of `a`: those of `map`, and the others by their
/// order.
fn partners(a: &[u32], b: &[u32], map: &[(u32, Option<u32>)]) -> Result<Vec<Option<usize>>> {
    let place = |ids: &[u32], id: u32, of: &str| {
        let at = ids.iter().position(|&known| known == id);
        at.with_context(|| {
            format!(
                "--map names object {id}, and {of} has the objects {}",
                listed(ids)
            )
        })
    };
    let mut found = vec![None; a.len()];
    let mut taken = vec![false; b.len()];
    for &(from, to) in map {
        let from_at = place(a, from, "the first file")?;
        ensure!(
            found[from_at].is_none(),
            "--map names object {from} of the first file twice"
        );
        found[from_at] = Some(match to {
            Some(to) => {
                let at = place(b, to, "the other file")?;
                ensure!(
                    !taken[at],
                    "--map names object {to} of the other file twice"
                );
                taken[at] = true;
                Some(at)
            }
            None => None,
        });
    }
    let mut left = (0..b.len()).filter(|&k| !taken[k]);
    Ok(found
        .into_iter()
        .map(|to| to.unwrap_or_else(|| left.next()))
        .collect())
}

fn listed(ids: &[u32]) -> String {
    let ids: Vec<_> = ids.iter().map(ToString::to_string).collect();
    if ids.is_empty() {
        "none".into()
    } else {
        ids.join(" ")
    }
}

impl Pairing {
    fn new(a: &Side, b: &Side, map: &[(u32, Option<u32>)]) -> Result<Self> {
        let beds = [&a.elements.bed, &b.elements.bed];
        let mut pairs = Vec::new();
        for (k, (_, name)) in beds[0].iter().enumerate() {
            let other = beds[1].iter().position(|(_, of)| of == name);
            pairs.extend(other.map(|other| (k, other)));
        }
        let objects = partners(&a.elements.objects, &b.elements.objects, map)?;
        let of =
            |(k, to): (usize, &Option<usize>)| to.map(|to| (beds[0].len() + k, beds[1].len() + to));
        pairs.extend(objects.iter().enumerate().filter_map(of));
        Ok(Self { pairs, objects })
    }
}

/// What one reading of both sides gave.
struct Walk {
    pairs: Vec<Pair>,
    /// Samples compared, on the clock of A.
    from: i64,
    to: i64,
    shift: Option<Shift>,
    better: Option<Vec<Option<usize>>>,
    /// Another mapping was looked for.
    sought: bool,
}

impl Walk {
    /// The share of the time of all pairs in which something differs.
    fn share(&self) -> f64 {
        let any: i64 = self.pairs.iter().map(|pair| pair.any).sum();
        any as f64 / ((self.to - self.from) as f64 * self.pairs.len().max(1) as f64)
    }

    /// The mean difference of all fields over the time of all pairs, each in
    /// what is near to the eyes of a shift, and one side alone as a whole step
    /// of the position.
    fn apart(&self) -> f64 {
        let of = |pair: &Pair| {
            (pair.position.sum + pair.size.sum + (pair.activity.0 + pair.alone.0) as f64) / NEAR
                + pair.gain.sum / NEAR_DB
        };
        let sum: f64 = self.pairs.iter().map(of).sum();
        sum / ((self.to - self.from) as f64 * self.pairs.len().max(1) as f64)
    }
}

/// Samples from the first to the one that is out, on the clock of A.
type Span = (i64, i64);

/// The time the sides have in common with sample T of A beside T + `offset` of
/// B; that of a set without its audio is as long as the other side, or goes to
/// the end of the last ramp of both.
fn common(sides: [&Side; 2], offset: i64) -> Span {
    let ends = match sides.map(|side| side.length.map(|n| n as i64)) {
        [None, None] => {
            let last = sides.map(|side| side.last as i64);
            return ((-offset).max(0), last[0].max(last[1] - offset) + 1);
        }
        known => known.map(|n| n.unwrap_or(i64::MAX)),
    };
    let to = ends[0].min(ends[1].saturating_sub(offset));
    ((-offset).max(0), to)
}

/// The mean difference without a shift of B and with it, over the same samples
/// of A, over the same of B, and over the same of both: a shift leaves out the
/// start of one side and the end of the other, and what differs there alone
/// is no reason to believe it. `whole` is the walk with the shift.
fn with_and_without(
    sides: [&Side; 2],
    pairing: &Pairing,
    shift: i64,
    whole: &Walk,
) -> Result<Vec<[f64; 2]>> {
    let both = |a: Span, b: Span| (a.0.max(b.0), a.1.min(b.1));
    let by = |span: Span, by: i64| (span.0 + by, span.1 + by);
    let unmoved = common(sides, 0);
    let of_a = both(unmoved, (whole.from, whole.to));
    let of_b = both(unmoved, by((whole.from, whole.to), shift));
    let of_both = both(of_a, of_b);
    let apart = |offset: i64, span: Span| -> Result<f64> {
        if offset == shift && span == (whole.from, whole.to) {
            return Ok(whole.apart());
        }
        Ok(walk(sides, pairing, offset, Some(span), false)?.apart())
    };
    [
        (of_a, of_a),
        (of_b, by(of_b, -shift)),
        (of_both, both(of_both, by(of_both, -shift))),
    ]
    .into_iter()
    .filter(|(now, then)| now.0 < now.1 && then.0 < then.1)
    .map(|(now, then)| Ok([apart(0, now)?, apart(shift, then)?]))
    .collect()
}

/// Reads both sides once, sample T of A beside T + `offset` of B, and compares
/// them over `span`, or over all they have in common; `look` for a shift and a
/// better mapping as well.
fn walk(
    sides: [&Side; 2],
    pairing: &Pairing,
    offset: i64,
    span: Option<Span>,
    look: bool,
) -> Result<Walk> {
    let moved = [0, offset];
    let (from, to) = span.unwrap_or_else(|| common(sides, offset));
    ensure!(
        from < to,
        "with --offset {offset} the two have no time in common"
    );
    let mut pairs: Vec<_> = pairing
        .pairs
        .iter()
        .map(|&(a, b)| Pair::new(a, b, from))
        .collect();
    let count = sides.map(|side| side.elements.bed.len() + side.elements.objects.len());
    let mut tracks = [0, 1].map(|side: usize| -> Vec<Track> {
        let beds = sides[side].elements.bed.len();
        let new = |k| Track::new(k < beds, -moved[side]);
        (0..count[side]).map(new).collect()
    });
    let ids = sides.map(|side| -> BTreeMap<u32, usize> {
        let beds = side.elements.bed.iter().map(|(id, _)| id);
        beds.chain(&side.elements.objects)
            .enumerate()
            .map(|(k, &id)| (id, k))
            .collect()
    });
    let mut pair_of = count.map(|n| vec![None; n]);
    for (k, pair) in pairs.iter().enumerate() {
        pair_of[0][pair.a] = Some(k);
        pair_of[1][pair.b] = Some(k);
    }
    // each on its own clock, so that a shift is the same at every --offset
    let unmoved = common(sides, 0).1;
    let spans = [0, 1].map(|side: usize| {
        let end = sides[side].length.map_or(unmoved, |n| n as i64);
        (-moved[side], end - moved[side])
    });
    let reach = SHIFT_SECONDS * i64::from(sides[0].rate);
    let mut shifts = look.then(|| {
        let elements = pairs.iter().map(|pair| [pair.a, pair.b]).collect();
        Shifts::new(reach, spans, count, elements)
    });
    let objects = [0, 1].map(|side: usize| sides[side].elements.bed.len()..count[side]);
    let held = objects[0].len() * objects[1].len();
    let step = instants((to - from) as u64, held as u64).filter(|_| look);
    let mut grid = step.map(|step| Grid {
        step,
        next: from,
        apart: vec![0.0; held],
        objects,
        instants: 0,
    });
    let mut events = [Events::of(sides[0])?, Events::of(sides[1])?];
    loop {
        let at = |side: usize| {
            events[side]
                .next
                .map(|update| (update.sample as i64 - moved[side], side, update))
        };
        let Some((t, side, update)) = [at(0), at(1)]
            .into_iter()
            .flatten()
            .min_by_key(|e| (e.0, e.1))
        else {
            break;
        };
        if t >= to && !look {
            break;
        }
        let element = ids[side][&update.id];
        let pair = pair_of[side][element];
        if let Some(pair) = pair.map(|k| &mut pairs[k]) {
            pair.advance(&tracks[0][pair.a], &tracks[1][pair.b], t.min(to));
        }
        if let Some(grid) = &mut grid {
            grid.advance(&tracks, t.min(to));
        }
        let track = &mut tracks[side][element];
        if track.begun.is_some_and(|begun| begun < t) {
            placed(sides[side], element, track)?;
        }
        track.take(&update, t);
        if let (Some(shifts), Some(pair)) = (&mut shifts, pair) {
            shifts.event(side, element, pair, track, t);
        }
        events[side].advance()?;
    }
    for (side, tracks) in sides.iter().zip(&tracks) {
        for (element, track) in tracks.iter().enumerate() {
            placed(side, element, track)?;
        }
    }
    for pair in &mut pairs {
        pair.advance(&tracks[0][pair.a], &tracks[1][pair.b], to);
    }
    let shift = shifts.map(Shifts::finish);
    let sought = grid.is_some();
    let better = grid.and_then(|mut grid| {
        grid.advance(&tracks, to);
        grid.better(&pairing.objects)
    });
    Ok(Walk {
        pairs,
        from,
        to,
        shift,
        better,
        sought,
    })
}

/// That the events at the first sample of an object gave it a place, asked
/// once they are all taken.
fn placed(side: &Side, element: usize, track: &Track) -> Result<()> {
    if let Some(first) = track.begun.filter(|_| !track.placed) {
        let id = side.elements.objects[element - side.elements.bed.len()];
        bail!(
            "{}: the first event of object {id} gives no position (sample {first} on the clock of \
             the first file); `oadec master-check` lists what is wrong with a set",
            side.name
        );
    }
    Ok(())
}

/// A mapping as `--map` takes it: what changes of `present`, or, where that
/// alone would not give it, every object.
fn as_map(a: &[u32], b: &[u32], found: &[Option<usize>], present: &[Option<usize>]) -> String {
    let entries = |all: bool| -> Vec<_> {
        let kept = (0..a.len()).filter(|&k| all || found[k] != present[k]);
        kept.map(|k| (a[k], found[k].map(|k| b[k]))).collect()
    };
    let mut map = entries(false);
    if partners(a, b, &map).ok().as_deref() != Some(found) {
        map = entries(true);
    }
    let entry = |(a, b): &(u32, Option<u32>)| match b {
        Some(b) => format!("{a}={b}"),
        None => format!("{a}=none"),
    };
    map.iter().map(entry).collect::<Vec<_>>().join(",")
}

/// The finished comparison, as it is told.
struct Report<'a> {
    sides: [&'a Side; 2],
    walk: Walk,
    offset: i64,
    map: Vec<(u32, Option<u32>)>,
    /// The elements that one side alone has: which side, its name, and that it
    /// is an object.
    unpaired: Vec<(usize, String, bool)>,
    better: Option<String>,
    /// The share that differs at the shift that was tried.
    at_shift: Option<f64>,
}

impl Report<'_> {
    fn span(&self) -> f64 {
        (self.walk.to - self.walk.from) as f64
    }

    fn time(&self, sample: i64) -> String {
        format_duration(sample as f64 / f64::from(self.sides[0].rate))
    }

    fn name(&self, side: usize, element: usize) -> String {
        let elements = &self.sides[side].elements;
        match elements.bed.get(element) {
            Some((_, name)) => format!("bed {}", name.escape_debug()),
            None => format!("object {}", elements.objects[element - elements.bed.len()]),
        }
    }

    fn lengths(&self) -> Option<(u64, u64)> {
        Some((self.sides[0].length?, self.sides[1].length?)).filter(|(a, b)| a != b)
    }

    /// The side without its audio that has events past the end of the other,
    /// so that it is longer, though not known by how much.
    fn goes_on(&self) -> Option<usize> {
        let ends = self.sides.map(|side| side.length.map(|n| n as i64));
        let latest = self.sides.map(|side| side.latest as i64);
        match ends {
            [None, Some(end)] if latest[0] >= end - self.offset => Some(0),
            [Some(end), None] if latest[1] - self.offset >= end => Some(1),
            _ => None,
        }
    }

    /// The pairs that differ, the one that does so for longest first.
    fn different(&self) -> Vec<&Pair> {
        let mut pairs: Vec<_> = self.walk.pairs.iter().filter(|pair| pair.any > 0).collect();
        pairs.sort_by_key(|pair| Reverse(pair.any));
        pairs
    }

    fn equal(&self) -> bool {
        self.different().is_empty() && self.kinds().is_empty()
    }

    fn clean(&self) -> bool {
        self.sides.iter().all(|side| side.faults.is_empty())
    }

    /// What differs, by the names of docs/compare-metadata.md.
    fn kinds(&self) -> Vec<&'static str> {
        let any = |of: fn(&Pair) -> i64| self.walk.pairs.iter().any(|pair| of(pair) > 0);
        let one = |object: bool| self.unpaired.iter().any(|(_, _, of)| *of == object);
        [
            ("position", any(|p| p.position.samples)),
            ("gain", any(|p| p.gain.samples)),
            ("size", any(|p| p.size.samples)),
            ("activity", any(|p| p.activity.0)),
            ("metadata", any(|p| p.alone.0)),
            ("objects", one(true)),
            ("bed", one(false)),
            (
                "length",
                self.lengths().is_some() || self.goes_on().is_some(),
            ),
        ]
        .into_iter()
        .filter_map(|(kind, there)| there.then_some(kind))
        .collect()
    }

    fn to_json(&self) -> Value {
        let differs = |of: &Differs, value: &dyn Fn(&Values) -> Value| {
            json!({
                "largest": of.largest,
                "sample": (of.largest > 0.0).then_some(of.at),
                "a": (of.largest > 0.0).then(|| value(&of.values.0)),
                "b": (of.largest > 0.0).then(|| value(&of.values.1)),
                "mean": of.sum / self.span(),
                "time_share": of.samples as f64 / self.span(),
            })
        };
        let time = |(samples, first): (i64, i64)| {
            json!({
                "sample": (samples > 0).then_some(first),
                "time_share": samples as f64 / self.span(),
            })
        };
        let beds = self.sides.map(|side| side.elements.bed.len());
        let element = |pair: &Pair| {
            let bed = self.sides[0].elements.bed.get(pair.a);
            let id = |side: usize, k: usize| {
                let of = &self.sides[side].elements;
                of.bed
                    .get(k)
                    .map_or_else(|| of.objects[k - beds[side]], |(id, _)| *id)
            };
            json!({
                "a": id(0, pair.a),
                "b": id(1, pair.b),
                "bed": bed.map(|(_, name)| name),
                "time_share": pair.any as f64 / self.span(),
                "position": differs(&pair.position, &|v| json!(v[..SIZE])),
                // minus infinity is null
                "gain_db": differs(&pair.gain, &|v| json!(decibels(v[GAIN]))),
                "size": differs(&pair.size, &|v| json!(v[SIZE])),
                "activity": time(pair.activity),
                "metadata": time(pair.alone),
            })
        };
        let only = |side: usize, object: bool| -> Vec<&str> {
            let of = self
                .unpaired
                .iter()
                .filter(|(s, _, o)| *s == side && *o == object);
            of.map(|(_, name, _)| name.as_str()).collect()
        };
        let shift = |found: bool, reason: Option<&str>, best: Option<(i64, u32, f64)>| {
            json!({
                "found": found,
                "reason": reason,
                "samples": best.map(|(shift, ..)| self.offset + shift),
                "matched": best.map(|(_, matched, _)| matched),
                "matched_share": best.map(|(.., share)| share),
                "time_share_with_it": self.at_shift,
            })
        };
        json!({
            "a": self.sides[0].to_json(),
            "b": self.sides[1].to_json(),
            "sample_rate": self.sides[0].rate,
            "offset": self.offset,
            "map": self.map.iter().map(|(a, b)| json!({"a": a, "b": b})).collect::<Vec<_>>(),
            "compared": {"first_sample": self.walk.from, "samples": self.walk.to - self.walk.from},
            "same_up_to": {
                "position": SAME_POSITION, "gain_db": SAME_GAIN_DB, "size": SAME_SIZE,
            },
            "differences": self.kinds(),
            "time_share": self.walk.share(),
            "elements": self.walk.pairs.iter().map(element).collect::<Vec<_>>(),
            "objects_only_in_a": only(0, true),
            "objects_only_in_b": only(1, true),
            "bed_only_in_a": only(0, false),
            "bed_only_in_b": only(1, false),
            "shift": match self.walk.shift {
                Some(Shift::Found(at, n, share)) => shift(true, None, Some((at, n, share))),
                Some(Shift::NoOne(at, n, share)) => {
                    shift(false, Some("none_fits"), Some((at, n, share)))
                }
                Some(Shift::Repeats(at, n, share)) => {
                    shift(false, Some("repeats"), Some((at, n, share)))
                }
                Some(Shift::Still) | None => shift(false, Some("few_changes"), None),
            },
            "map_sought": self.walk.sought,
            "better_map": self.better,
            "verdict": if self.equal() { "equal" } else { "different" },
            "exit_code": if self.equal() && self.clean() { 0 } else { crate::EXIT_NONCONFORMANT },
        })
    }

    fn text(&self, out: &mut dyn Write) -> io::Result<()> {
        let different = self.different();
        if self.equal() {
            writeln!(
                out,
                "Result:   EQUAL: {} elements over {} samples ({})",
                self.walk.pairs.len(),
                self.walk.to - self.walk.from,
                self.time(self.walk.to - self.walk.from)
            )?;
        } else {
            writeln!(
                out,
                "Result:   DIFFERENT in {}: {} of {} elements differ, {:.2} % of their time",
                self.kinds().join(", "),
                different.len(),
                self.walk.pairs.len(),
                100.0 * self.walk.share()
            )?;
        }
        for (side, letter) in self.sides.iter().zip(["A", "B"]) {
            let length = side
                .length
                .map_or("length not known, nor compared".into(), |n| {
                    let seconds = format_duration(n as f64 / f64::from(side.rate));
                    format!("{n} samples ({seconds})")
                });
            writeln!(
                out,
                "{letter}:        {} ({}): {} bed channels, {} objects, {length}",
                side.name,
                side.kind,
                side.elements.bed.len(),
                side.elements.objects.len()
            )?;
        }
        if self.offset != 0 {
            writeln!(
                out,
                "Offset:   sample T of A against T {:+} of B",
                self.offset
            )?;
        }
        if let Some((a, b)) = self.lengths() {
            let way = if b < a { "shorter" } else { "longer" };
            writeln!(out, "Length:   B is {} samples {way} than A", a.abs_diff(b))?;
        }
        if let Some(side) = self.goes_on() {
            writeln!(
                out,
                "Length:   {} has events up to sample {}, past the end of {}, which are not compared",
                ["A", "B"][side],
                self.sides[side].latest,
                ["A", "B"][1 - side]
            )?;
        }
        for (side, letter) in ["A", "B"].into_iter().enumerate() {
            let only: Vec<_> = (self.unpaired.iter())
                .filter(|(of, ..)| *of == side)
                .map(|(_, name, object)| {
                    format!(
                        "{} {}",
                        if *object { "object" } else { "bed" },
                        name.escape_debug()
                    )
                })
                .collect();
            if !only.is_empty() {
                writeln!(out, "Only in {letter}: {}", only.join(", "))?;
            }
        }
        for pair in different.iter().take(LISTED) {
            self.element(pair, out)?;
        }
        if different.len() > LISTED {
            writeln!(
                out,
                "          {} more elements differ (--json has all)",
                different.len() - LISTED
            )?;
        }
        self.hints(out)?;
        writeln!(out, "Not compared: {NOT_COMPARED}")
    }

    fn element(&self, pair: &Pair, out: &mut dyn Write) -> io::Result<()> {
        let (a, b) = (self.name(0, pair.a), self.name(1, pair.b));
        let name = if a == b {
            a
        } else {
            format!("{a} against {b}")
        };
        let share = |samples: i64| 100.0 * samples as f64 / self.span();
        writeln!(out, "{name}: {:.2} % of the time", share(pair.any))?;
        let position = |v: &Values| format!("[{:.3}, {:.3}, {:.3}]", v[0], v[1], v[2]);
        let gain = |v: &Values| format!("{:.2} dB", decibels(v[GAIN]));
        let size = |v: &Values| format!("{:.3}", v[SIZE]);
        type Shown<'a> = &'a dyn Fn(&Values) -> String;
        let fields: [(&str, &Differs, Shown<'_>, &str); 3] = [
            ("position", &pair.position, &position, ""),
            ("gain", &pair.gain, &gain, " dB"),
            ("size", &pair.size, &size, ""),
        ];
        for (field, of, value, unit) in fields {
            if of.samples > 0 {
                writeln!(
                    out,
                    "  {field:<9} up to {:.3}{unit} at sample {} ({}): {} against {}; mean {:.4}{unit}, {:.2} % of the time",
                    of.largest,
                    of.at,
                    self.time(of.at),
                    value(&of.values.0),
                    value(&of.values.1),
                    of.sum / self.span(),
                    share(of.samples)
                )?;
            }
        }
        for (what, (samples, first)) in [
            ("activity  one alone is active", pair.activity),
            ("metadata  one alone has any", pair.alone),
        ] {
            if samples > 0 {
                let time = self.time(first);
                writeln!(
                    out,
                    "  {what} from sample {first} ({time}), {:.2} % of the time",
                    share(samples)
                )?;
            }
        }
        Ok(())
    }

    /// What was measured beside the differences, and what could be asked for.
    fn hints(&self, out: &mut dyn Write) -> io::Result<()> {
        if self.equal() {
            return Ok(());
        }
        let total = |shift: i64| self.offset + shift;
        match self.walk.shift {
            Some(Shift::Found(shift, matched, _)) if shift != 0 => {
                let ends = total(shift);
                let way = if ends < 0 { "earlier" } else { "later" };
                if ends == 0 {
                    return writeln!(
                        out,
                        "Shift:    none without --offset ({matched} arrivals match): {:.2} % of the time differs then and not {:.2} %",
                        100.0 * self.at_shift.unwrap_or_default(),
                        100.0 * self.walk.share()
                    ).and_then(|()| self.mapping(out));
                }
                writeln!(
                    out,
                    "Shift:    B is {} samples {way} than A ({matched} arrivals match); not applied: with --offset {ends}, {:.2} % of the time differs and not {:.2} %",
                    ends.unsigned_abs(),
                    100.0 * self.at_shift.unwrap_or_default(),
                    100.0 * self.walk.share()
                )?;
            }
            Some(Shift::Found(_, matched, _)) => {
                writeln!(
                    out,
                    "Shift:    none{} ({matched} arrivals match)",
                    self.beside()
                )?;
            }
            Some(Shift::Repeats(..)) => writeln!(
                out,
                "Shift:    not determined: the metadata repeats, and several shifts fit alike"
            )?,
            Some(Shift::NoOne(shift, matched, share)) => writeln!(
                out,
                "Shift:    not determined: no one shift fits; {} brings {matched} arrivals together ({:.0} %){}",
                match total(shift) {
                    0 => "no shift at all".into(),
                    by => format!("{by:+} samples"),
                },
                100.0 * share,
                match self.at_shift {
                    Some(_) => ", and leaves more than half of the difference",
                    None => "",
                }
            )?,
            Some(Shift::Still) | None => writeln!(
                out,
                "Shift:    not determined: the metadata comes to rest too seldom to show one"
            )?,
        }
        self.mapping(out)
    }

    fn mapping(&self, out: &mut dyn Write) -> io::Result<()> {
        if let Some(map) = &self.better {
            writeln!(
                out,
                "Mapping:  another fits much better, and is not applied: --map {map}"
            )?;
        }
        if !self.walk.sought {
            let [a, b] = self.sides.map(|side| side.elements.objects.len());
            writeln!(
                out,
                "Mapping:  not looked at: {a} objects against {b} are too many to try another"
            )?;
        }
        Ok(())
    }

    const fn beside(&self) -> &'static str {
        if self.offset == 0 {
            ""
        } else {
            " beside --offset"
        }
    }
}

/// Compares the object metadata of `file` with that of the file `args` name,
/// and writes the report to `out`. Whether they are equal, and both streams
/// without a fault.
pub(crate) fn run(
    file: &Path,
    args: &Args,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> Result<bool> {
    let other = args
        .metadata
        .as_deref()
        .context("--metadata names a file")?;
    ensure!(
        file.as_os_str() != STDIN || other.as_os_str() != STDIN,
        "standard input is one stream, and the comparison takes two"
    );
    let folder = Folder::new().context("making a temporary folder")?;
    let a = Side::read(file, crate::track_wanted(), "a", &folder, || {
        crate::stream_named(file)
    })?;
    let mut told = None;
    let b = Side::read(other, args.metadata_track, "b", &folder, || {
        let source = Source::named(other, args.metadata_track)?;
        if let Some(track) = source.track() {
            writeln!(err, "{}", track.line())?;
            told = Some(track.clone());
        }
        Ok(crate::progress::watched(source))
    })?;
    // of the first file the caller says it
    for line in told
        .iter()
        .flat_map(oadec_engine::source::ContainerTrack::said)
    {
        writeln!(err, "{line}")?;
    }
    // and what is wrong with it
    for (side, letter, said) in [(&a, "A", a.of_stream), (&b, "B", b.faults.len())] {
        if said > 0 {
            writeln!(
                err,
                "{letter}: integrity: {}",
                side.faults[..said].join(", ")
            )?;
        }
        for line in &side.remarks {
            writeln!(err, "{letter}: {line}")?;
        }
    }
    ensure!(
        a.rate == b.rate,
        "A is at {} Hz and B at {} Hz: their metadata is compared on one clock alone",
        a.rate,
        b.rate
    );
    let sides = [&a, &b];
    let offset = args.offset.unwrap_or_default();
    let pairing = Pairing::new(&a, &b, &args.map)?;
    let mut walked = walk(sides, &pairing, offset, None, true)?;
    let mut at_shift = None;
    if let Some(Shift::Found(shift, matched, share)) = walked.shift
        && (shift, offset) != (0, 0)
    {
        let by = offset + shift;
        // where the two have no time in common under it, it is none
        let span = common(sides, by);
        let mut helps = by == 0;
        if span.0 < span.1 {
            let then = walk(sides, &pairing, by, None, false)?;
            at_shift = Some(then.share());
            // held to no shift and not to --offset, at which it is as true
            if by != 0 {
                let means = with_and_without(sides, &pairing, by, &then)?;
                helps = means.iter().any(|[now, left]| left < now)
                    && means.iter().all(|[now, left]| *left <= SHIFT_LEAVES * now);
            }
        }
        if !helps {
            walked.shift = Some(Shift::NoOne(shift, matched, share));
        }
    }
    let [ids_a, ids_b] = sides.map(|side| &side.elements.objects[..]);
    let better = walked.better.take();
    let better = better.map(|found| as_map(ids_a, ids_b, &found, &pairing.objects));
    let mut unpaired = Vec::new();
    for (side, of) in sides.iter().enumerate() {
        let beds = of.elements.bed.len();
        let names = of.elements.bed.iter().map(|(_, name)| name.clone());
        let names = names.chain(of.elements.objects.iter().map(ToString::to_string));
        for (k, name) in names.enumerate() {
            if !pairing.pairs.iter().any(|&(a, b)| [a, b][side] == k) {
                unpaired.push((side, name, k >= beds));
            }
        }
    }
    let map = ids_a.iter().zip(&pairing.objects);
    let mut report = Report {
        sides,
        walk: walked,
        offset,
        map: map.map(|(&a, b)| (a, b.map(|b| ids_b[b]))).collect(),
        unpaired,
        better,
        at_shift,
    };
    if report.equal() {
        report.better = None;
    }
    if args.json {
        writeln!(out, "{}", report.to_json())?;
    } else {
        report.text(out)?;
    }
    Ok(report.equal() && report.clean())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Numbers that look random and are the same in every run.
    struct Dice(u64);

    impl Dice {
        fn below(&mut self, n: u64) -> u64 {
            self.0 = self
                .0
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            (self.0 >> 33) % n
        }

        /// Steps of a tenth from -1 to 1.
        fn coordinate(&mut self) -> f64 {
            self.below(21) as f64 / 10.0 - 1.0
        }
    }

    /// Events of an object at the start and at some samples before `end`,
    /// each with the fields that dice give it.
    fn events(dice: &mut Dice, end: i64) -> Vec<(i64, Update)> {
        let mut out = Vec::new();
        let mut t = 0;
        while t < end {
            let mut given = |odds| t == 0 || dice.below(odds) == 0;
            let [pos, gain, size, active, ramp] = [2, 3, 3, 4, 2].map(&mut given);
            let gains = [0.0, -6.0, 3.0, -90.0, -120.0, f64::NEG_INFINITY];
            out.push((
                t,
                Update {
                    pos: pos.then(|| [dice.coordinate(), dice.coordinate(), dice.coordinate()]),
                    gain: gain.then(|| gains[dice.below(6) as usize]),
                    size: size.then(|| dice.below(5) as f64 / 4.0),
                    active: active.then(|| dice.below(4) > 0),
                    ramp: ramp.then(|| [0, 7, 64, 200][dice.below(4) as usize]),
                    ..Update::default()
                },
            ));
            t += dice.below(90) as i64;
        }
        out
    }

    /// What a pair comes to by looking at every sample.
    #[derive(Default)]
    struct Counted {
        samples: [i64; 5],
        sums: [f64; 3],
        largest: [f64; 3],
        any: i64,
        /// The three differences at every sample.
        apart: Vec<[f64; 3]>,
    }

    impl Counted {
        fn look(&mut self, a: &Track, b: &Track, t: i64) {
            let (u, v) = (a.value(t), b.value(t));
            let gain = |v: &Values| 20.0 * v[GAIN].max(1e-5).log10();
            let position = (0..3).map(|k| (u[k] - v[k]).abs()).fold(0.0, f64::max);
            let apart = [
                position,
                (gain(&u) - gain(&v)).abs(),
                (u[SIZE] - v[SIZE]).abs(),
            ];
            let mut any = a.active != b.active;
            self.samples[3] += i64::from(any);
            for (k, limit) in [0.001, 0.05, 0.001].into_iter().enumerate() {
                self.sums[k] += apart[k];
                self.largest[k] = self.largest[k].max(apart[k]);
                self.samples[k] += i64::from(apart[k] > limit);
                any |= apart[k] > limit;
            }
            self.any += i64::from(any);
            self.apart.push(apart);
        }
    }

    /// The stretches between events, judged as a whole, come to what looking
    /// at every sample does.
    #[test]
    fn r21_p6_a_stretch_is_judged_as_its_samples_are() {
        const END: i64 = 3000;
        for seed in 0..200 {
            let mut dice = Dice(seed);
            let lists = [events(&mut dice, END), events(&mut dice, END)];
            let mut tracks = [Track::new(false, 0), Track::new(false, 0)];
            let mut by_sample = tracks.clone();
            let mut pair = Pair::new(0, 0, 0);
            let mut all: Vec<_> = (0..2)
                .flat_map(|side| lists[side].iter().map(move |(t, u)| (*t, side, *u)))
                .collect();
            all.sort_by_key(|e| e.0);
            let mut counted = Counted::default();
            let mut next = all.iter().peekable();
            for t in 0..END {
                while let Some((_, side, update)) = next.next_if(|e| e.0 == t) {
                    by_sample[*side].take(update, t);
                }
                counted.look(&by_sample[0], &by_sample[1], t);
            }
            for (t, side, update) in &all {
                pair.advance(&tracks[0], &tracks[1], *t);
                tracks[*side].take(update, *t);
            }
            pair.advance(&tracks[0], &tracks[1], END);
            let fields = [&pair.position, &pair.gain, &pair.size];
            for (k, of) in fields.into_iter().enumerate() {
                assert_eq!(of.samples, counted.samples[k], "seed {seed}, field {k}");
                assert!(
                    (of.largest - counted.largest[k]).abs() < 1e-9,
                    "seed {seed}, field {k}"
                );
                let there = counted.apart[of.at as usize][k];
                assert!((there - of.largest).abs() < 1e-9, "seed {seed}, field {k}");
                // the mean is that of the line and not of its samples
                let off = (of.sum - counted.sums[k]).abs() / END as f64;
                assert!(
                    off < [0.002, 0.2, 0.002][k],
                    "seed {seed}, field {k}: {off}"
                );
                let (a, b) = of.values;
                if k != 1 && of.largest > 0.0 {
                    let range = if k == 0 { 0..SIZE } else { SIZE..GAIN };
                    let there = range.map(|k| (a[k] - b[k]).abs()).fold(0.0, f64::max);
                    assert!((there - of.largest).abs() < 1e-9);
                }
            }
            assert_eq!(
                (pair.activity.0, pair.any),
                (counted.samples[3], counted.any),
                "seed {seed}"
            );
        }
    }

    /// What an element is at every sample before `end`, by the words of
    /// docs/compare-metadata.md alone; `None` before its first event.
    fn plainly(events: &[Update], id: u32, bed: bool, end: i64) -> Vec<Option<(Values, bool)>> {
        let (mut from, mut goal) = ([0.0, 0.0, 0.0, 0.0, 1.0], [0.0, 0.0, 0.0, 0.0, 1.0]);
        let (mut at, mut ramp, mut active, mut begun) = (0, 0, true, false);
        let mut out = Vec::new();
        for t in 0..end {
            let gone = (t - at) as f64 / f64::from(ramp.max(1));
            let mut now: Values = std::array::from_fn(|k| from[k] + (goal[k] - from[k]) * gone);
            if t >= at + i64::from(ramp) {
                now = goal;
            }
            let here = |e: &&Update| e.id == id && e.sample as i64 == t;
            for event in events.iter().filter(here) {
                let [x, y, z] = event.pos.unwrap_or([goal[0], goal[1], goal[2]]);
                let gain = event.gain.map_or(goal[4], |db| 10f64.powf(db / 20.0));
                goal = [x, y, z, event.size.unwrap_or(goal[3]), gain];
                active = event.active.unwrap_or(active);
                // one that is not given stays that of the event before
                ramp = event.ramp.unwrap_or(ramp);
                (at, from) = (t, now);
            }
            if at == t && !begun && events.iter().any(|e| here(&e)) {
                begun = t == 0 || !bed;
                from = if begun { goal } else { from };
                begun = true;
            }
            if t >= at + i64::from(ramp) {
                now = goal;
            } else if at == t {
                now = from;
            }
            out.push((begun || bed).then_some((now, active)));
        }
        out
    }

    /// A set of an LFE and two objects, of `frames` silent samples or without
    /// audio.
    fn made(folder: &Folder, name: &str, events: &[Update], frames: Option<i64>) -> PathBuf {
        let atmos = folder.0.join(format!("{name}.atmos"));
        let header = format!(
            "\
version: 0.5.1
presentations:
  - type: home
    metadata: {name}.atmos.metadata
    audio: {name}.atmos.audio
    bedInstances:
      - channels:
          - channel: LFE
            ID: 3
    objects:
      - ID: 10
      - ID: 11
"
        );
        let mut text = "\
sampleRate: 48000
events:
"
        .to_owned();
        for e in events {
            text += &format!("  - ID: {}\n    samplePos: {}\n", e.id, e.sample);
            let fields = [
                e.pos.map(|pos| format!("pos: {pos:?}")),
                e.gain.map(|gain| format!("gain: {gain:?}")),
                e.size.map(|size| format!("size: {size:?}")),
                e.active.map(|active| format!("active: {active}")),
                e.ramp.map(|ramp| format!("rampLength: {ramp}")),
            ];
            for field in fields.into_iter().flatten() {
                text += &format!("    {field}\n");
            }
        }
        std::fs::write(&atmos, header).unwrap();
        std::fs::write(folder.0.join(format!("{name}.atmos.metadata")), text).unwrap();
        let audio = folder.0.join(format!("{name}.atmos.audio"));
        let _ = std::fs::remove_file(&audio);
        if let Some(frames) = frames {
            let mut caf = b"caff\0\x01\0\0desc\0\0\0\0\0\0\0\x20".to_vec();
            caf.extend(48_000f64.to_be_bytes());
            caf.extend(b"lpcm");
            for word in [0u32, 9, 1, 3, 24] {
                caf.extend(word.to_be_bytes());
            }
            caf.extend(b"data");
            caf.extend((4 + 9 * frames).to_be_bytes());
            caf.resize(caf.len() + 4 + 9 * frames as usize, 0);
            std::fs::write(audio, caf).unwrap();
        }
        atmos
    }

    /// The whole command against a plain count: small sets that are the same,
    /// differ in a field of one event, are late or have nothing in common.
    #[test]
    fn r21_p6_the_verdict_is_that_of_a_plain_count() {
        let folder = Folder::new().unwrap();
        let mut told = [0; 2];
        for seed in 0..120 {
            let mut dice = Dice(1000 + seed);
            let mut set = || -> Vec<Update> {
                let mut all = Vec::new();
                for id in [3, 10, 11] {
                    let mut own = events(&mut dice, 250);
                    own.dedup_by_key(|e| e.0);
                    all.extend(own.into_iter().map(|(t, update)| Update {
                        id,
                        sample: t as u64,
                        ..update
                    }));
                }
                all
            };
            let (a, other) = (set(), set());
            let (mut b, mut offset) = (a.clone(), 0);
            match dice.below(6) {
                0 => b = other,
                1 => {
                    offset = 1 + dice.below(40) as i64;
                    for event in b.iter_mut().filter(|e| e.sample > 0) {
                        event.sample += offset as u64;
                    }
                }
                2 => {}
                how => {
                    // the last event of all, or of one element
                    let id = [3, 10, 11][dice.below(3) as usize];
                    let of = |e: &&mut Update| how < 5 || e.id == id;
                    let last = b.iter_mut().filter(of).max_by_key(|e| e.sample).unwrap();
                    match dice.below(5) {
                        0 => last.pos = Some([0.55, -0.35, 1.0]),
                        1 => last.gain = Some(-13.0),
                        2 => last.size = Some(0.6),
                        3 => last.active = Some(!last.active.unwrap_or(true)),
                        _ => last.ramp = Some(33),
                    }
                }
            }
            let latest = |of: &[Update]| of.iter().map(|e| e.sample as i64).max().unwrap();
            let end = |of: &[Update]| {
                let one = |id: u32| {
                    let own = || of.iter().filter(move |e| e.id == id);
                    let ramp = own().filter_map(|e| e.ramp).next_back().unwrap_or(0);
                    own().map(|e| e.sample as i64).max().unwrap() + i64::from(ramp)
                };
                [3, 10, 11].map(one).into_iter().max().unwrap()
            };
            let long = latest(&a).max(latest(&b)) - 20 + dice.below(60) as i64;
            let frames = [
                [None; 2],
                [Some(long), None],
                [None, Some(long)],
                [Some(long); 2],
            ][dice.below(4) as usize];
            let to = match frames {
                [None, None] => end(&a).max(end(&b) - offset) + 1,
                [frames_a, frames_b] => {
                    let of_b = frames_b.map_or(i64::MAX, |n| n - offset);
                    frames_a.unwrap_or(i64::MAX).min(of_b)
                }
            };
            let longer = match frames {
                [Some(n), None] => latest(&b) - offset >= n,
                [None, Some(n)] => latest(&a) >= n - offset,
                _ => false,
            };
            let args = Args {
                metadata: Some(made(&folder, "b", &b, frames[1])),
                metadata_track: None,
                map: Vec::new(),
                offset: Some(offset),
                json: true,
            };
            let file = made(&folder, "a", &a, frames[0]);
            let mut said = Vec::new();
            let equal = run(&file, &args, &mut said, &mut io::sink()).unwrap();
            let said: Value = serde_json::from_slice(&said).unwrap();
            assert_eq!(said["compared"]["samples"], to, "seed {seed}");
            let mut differs = longer;
            for (k, id) in [3, 10, 11].into_iter().enumerate() {
                let one = plainly(&a, id, id == 3, to);
                let other = plainly(&b, id, id == 3, to + offset);
                let gain = |v: &Values| 20.0 * v[4].max(1e-5).log10();
                // a difference that is the least that counts can fall to
                // either side of it by its last bit
                let [least, most] = [1e-9, -1e-9].map(|bit| {
                    let pairs = one.iter().zip(&other[offset as usize..]);
                    let apart = pairs.filter(|pair| match pair {
                        (Some((u, on)), Some((v, there))) => {
                            on != there
                                || (0..4).any(|k| (u[k] - v[k]).abs() > 0.001 + bit)
                                || (gain(u) - gain(v)).abs() > 0.05 + bit
                        }
                        (one, other) => one.is_some() != other.is_some(),
                    });
                    apart.count()
                });
                let share = said["elements"][k]["time_share"].as_f64().unwrap();
                let count = (share * to as f64).round() as usize;
                assert!(
                    (least..=most).contains(&count),
                    "seed {seed}, {id}: {count} and not {least} to {most}"
                );
                assert_eq!(least > 0, most > 0, "seed {seed}, {id}");
                differs |= least > 0;
            }
            assert_eq!(equal, !differs, "seed {seed}: {said}");
            told[usize::from(equal)] += 1;
        }
        assert!(told.iter().all(|n| *n > 20), "{told:?}");
    }

    #[test]
    fn r21_p6_means_are_those_of_the_lines() {
        let close = |a: f64, b: f64| assert!((a - b).abs() < 1e-9, "{a} {b}");
        close(mean_of_largest(&[(1.0, 1.0)]), 1.0);
        close(mean_of_largest(&[(-1.0, 1.0)]), 0.5);
        // 1 - p up to a half and p from there
        close(mean_of_largest(&[(1.0, 0.0), (0.0, 1.0)]), 0.75);
        close(mean_of_largest(&[(1.0, 0.0), (0.0, -1.0)]), 0.75);
        let steps = 1_000_000;
        let by_steps = |a: (f64, f64), b: (f64, f64)| {
            let at = |u: (f64, f64), p: f64| u.0 + (u.1 - u.0) * p;
            let one = |k: i32| {
                let p = (f64::from(k) + 0.5) / f64::from(steps);
                decibels(at(a, p) / at(b, p)).abs()
            };
            (0..steps).map(one).sum::<f64>() / f64::from(steps)
        };
        for (a, b) in [
            ((1.0, 0.5), (1.0, 1.0)),
            ((1.0, 0.25), (0.5, 1.0)),
            ((0.1, 1.0), (0.2, 2.0)),
        ] {
            assert!((mean_decibels(a, b) - by_steps(a, b)).abs() < 1e-5);
        }
    }

    /// Several events at one sample are one, whatever their order in the file.
    #[test]
    fn r21_p6_events_of_one_sample_move_from_the_same_place() {
        let mut track = Track::new(false, 0);
        let at = |x: f64, ramp| Update {
            pos: Some([x, 0.0, 0.0]),
            ramp: Some(ramp),
            ..Update::default()
        };
        track.take(&at(-1.0, 100), 0);
        assert_eq!(track.value(0)[0], -1.0, "the first takes effect at once");
        track.take(&at(0.5, 0), 1000);
        track.take(&at(1.0, 100), 1000);
        assert_eq!(
            [1000, 1050, 1100].map(|t| track.value(t)[0]),
            [-1.0, 0.0, 1.0]
        );
        // a ramp that is cut short goes on from where it was
        track.take(&at(-1.0, 100), 2000);
        track.take(&at(1.0, 100), 2050);
        assert_eq!(
            [2050, 2100, 2150].map(|t| track.value(t)[0]),
            [0.0, 0.5, 1.0]
        );
        // what an event does not give stays as it was, its ramp among it
        let off = Update {
            active: Some(false),
            ..at(1.0, 100)
        };
        track.take(&off, 3000);
        let place = Update {
            pos: Some([0.0; 3]),
            ..Update::default()
        };
        track.take(&place, 4000);
        assert_eq!((track.value(4050)[0], track.active), (0.5, false));
    }

    /// Before its event an element is where it was, also without a ramp.
    #[test]
    fn r21_p6_a_value_before_the_event_is_a_number() {
        let mut track = Track::new(true, 0);
        let down = Update {
            gain: Some(-20.0),
            ramp: Some(0),
            ..Update::default()
        };
        track.take(&down, 1000);
        assert_eq!(
            [0, 999, 1000].map(|t| track.value(t)[GAIN]),
            [1.0, 1.0, 0.1]
        );
    }

    /// The arrivals of `events` in `0..end`, by their definition.
    fn arrivals(events: &[(i64, Update)], end: i64) -> Vec<Place> {
        let mut track = Track::new(false, 0);
        let mut all: Vec<Place> = Vec::new();
        let mut held: Option<Place> = None;
        let mut close = |place: Option<Place>, t: i64| {
            let there = |p: &Place| !p.counted && t - p.since >= STAYS;
            all.extend(place.filter(there).filter(|p| p.since < end));
        };
        for (t, update) in events {
            track.take(update, *t);
            let new = Place {
                sent: *t,
                since: t + track.ramp,
                values: track.to,
                active: track.active,
                counted: held.is_none(),
            };
            let moves = track.from != track.to;
            held = match held {
                Some(old) if old.sent == *t => Some(Place {
                    counted: old.counted,
                    ..new
                }),
                Some(old) if old.is_near(&new.values, new.active) => Some(Place {
                    since: if moves && *t <= old.since {
                        new.since
                    } else {
                        old.since
                    },
                    ..old
                }),
                old => {
                    close(old, *t);
                    Some(new)
                }
            };
        }
        close(held, end);
        all
    }

    /// Arrivals are dropped once none to come can match them: what is counted
    /// is what counting each against each gives.
    #[test]
    fn r21_p6_arrivals_that_are_dropped_are_not_missed() {
        const END: i64 = 400_000;
        const REACH: i64 = 20_000;
        let mut matched = 0;
        for seed in 0..60 {
            let mut dice = Dice(seed);
            // one side seldom moves, or both do so often
            let lists = [1, 1 + 40 * (seed as i64 % 3)].map(|rare| {
                let (mut t, mut out) = (0, Vec::new());
                while t < END {
                    let x = [-1.0, 0.0, 1.0, 1.03][dice.below(4) as usize];
                    let ramp = [0, 0, 1536, 5000][dice.below(4) as usize];
                    let update = Update {
                        pos: Some([x, 0.0, 0.0]),
                        ramp: Some(ramp),
                        ..Update::default()
                    };
                    out.push((t, update));
                    t += rare * (500 * (1 + dice.below(9) as i64));
                }
                out
            });
            let mut shifts = Shifts::new(REACH, [(0, END); 2], [1, 1], vec![[0, 0]]);
            let mut tracks = [Track::new(false, 0), Track::new(false, 0)];
            let mut all: Vec<_> = (0..2)
                .flat_map(|side| lists[side].iter().map(move |(t, u)| (*t, side, *u)))
                .collect();
            all.sort_by_key(|e| (e.0, e.1));
            for (t, side, update) in all {
                tracks[side].take(&update, t);
                shifts.event(side, 0, 0, &tracks[side], t);
                let held = shifts.sides.iter().map(|side| side.recent[0].len()).max();
                assert!(
                    held.unwrap() as i64 <= REACH / STAYS + 3,
                    "seed {seed}: {held:?}"
                );
            }
            for side in [0, 1] {
                shifts.settle(side, 0, END);
            }
            let mut counted = vec![0; 2 * REACH as usize + 1];
            let [a, b] = [0, 1].map(|side: usize| arrivals(&lists[side], END));
            for a in &a {
                for b in b.iter().filter(|b| b.is_near(&a.values, a.active)) {
                    let at = b.since - a.since + REACH;
                    if (0..=2 * REACH).contains(&at) {
                        counted[at as usize] += 1;
                        matched += 1;
                    }
                }
            }
            assert!(shifts.matched == counted, "seed {seed}");
            let totals = [0, 1].map(|side: usize| shifts.sides[side].total);
            assert_eq!(totals, [a.len() as u64, b.len() as u64], "seed {seed}");
        }
        assert!(matched > 1000, "{matched}");
    }

    #[test]
    fn r21_p6_the_work_of_a_mapping_has_a_ceiling() {
        // a full Atmos programme on each side, at every instant
        assert_eq!(instants(8192 * 1000, 118 * 118), Some(1000));
        assert_eq!(instants(16_383, 1), Some(2), "no more than 8192");
        assert_eq!(instants(10, 0), Some(1));
        for objects in [118, 500, 1000, 1448, 1449, 8192] {
            let pairs: u64 = objects * objects;
            match instants(1 << 30, pairs) {
                Some(step) => assert!((1 << 30) / step as u64 * pairs <= MAP_WORK),
                None => assert!(objects > 1448),
            }
        }
    }

    #[test]
    fn r21_p6_events_are_put_in_the_order_of_time() {
        let event = |sample, id| Update {
            sample,
            id,
            ..Update::default()
        };
        let mut out = Vec::new();
        let mut sort = Sort::new(&mut out, 2);
        for (sample, id) in [(5, 0), (3, 1), (5, 2), (4, 3), (9, 4)] {
            sort.take(event(sample, id)).unwrap();
        }
        // 3 and 4 are out: nothing before 4 is taken any more
        assert!(sort.take(event(3, 5)).is_err());
        let last = Update {
            ramp: Some(7),
            ..event(10, 6)
        };
        sort.take(last).unwrap();
        // an event without a rampLength has that of its element
        sort.take(event(11, 6)).unwrap();
        let sorted = Sorted {
            events: 7,
            latest: 11,
            last: 18,
        };
        assert_eq!(sort.finish().unwrap(), sorted);
        let read = out.as_chunks::<EVENT>().0.iter().map(unpacked);
        let read: Vec<_> = read.map(|e| (e.sample, e.id)).collect();
        assert_eq!(
            read,
            [(3, 1), (4, 3), (5, 0), (5, 2), (9, 4), (10, 6), (11, 6)]
        );
    }

    #[test]
    fn r21_p6_an_event_is_read_back_as_it_was() {
        let full = Update {
            id: 10,
            sample: 1 << 40,
            active: Some(false),
            pos: Some([-1.0, 0.25, 0.5]),
            gain: Some(f64::NEG_INFINITY),
            size: Some(0.75),
            ramp: Some(1536),
        };
        let none = Update {
            id: 3,
            sample: 7,
            ..Update::default()
        };
        for update in [
            full,
            none,
            Update {
                active: Some(true),
                ..none
            },
            Update {
                size: Some(0.0),
                ..none
            },
        ] {
            assert_eq!(unpacked(&packed(&update)), update);
        }
    }

    #[test]
    fn r21_p6_the_objects_not_named_go_by_their_order() {
        let of = |map: &[(u32, Option<u32>)]| partners(&[10, 11, 12], &[10, 11, 13], map);
        assert_eq!(of(&[]).unwrap(), [Some(0), Some(1), Some(2)]);
        assert_eq!(of(&[(10, Some(11))]).unwrap(), [Some(1), Some(0), Some(2)]);
        assert_eq!(of(&[(10, None)]).unwrap(), [None, Some(0), Some(1)]);
        for wrong in [
            &[(12, Some(12))][..],
            &[(13, Some(10))],
            &[(10, Some(10)), (10, None)],
            &[(10, Some(10)), (11, Some(10))],
        ] {
            assert!(of(wrong).is_err(), "{wrong:?}");
        }
    }

    #[test]
    fn r21_p6_another_mapping_is_told_where_it_fits_much_better() {
        let better = |apart: [f64; 4], present: [Option<usize>; 2]| {
            let grid = Grid {
                step: 1,
                next: 0,
                objects: [0..2, 0..2],
                apart: apart.to_vec(),
                instants: 1,
            };
            grid.better(&present)
        };
        let (order, crossed) = ([Some(0), Some(1)], vec![Some(1), Some(0)]);
        assert_eq!(better([0.5, 0.0, 0.0, 0.5], order), Some(crossed));
        // better, but by less than half
        assert_eq!(better([0.5, 0.3, 0.3, 0.5], order), None);
        // by half and more of nearly nothing
        assert_eq!(better([0.015, 0.0, 0.0, 0.015], order), None);
        // all alike: the one in use
        assert_eq!(better([0.0; 4], [Some(1), Some(0)]), None);
        // one that was left out by --map stays out
        assert_eq!(better([0.5, 0.0, 0.0, 0.5], [Some(0), None]), None);
    }

    #[test]
    fn r21_p6_a_mapping_is_told_as_it_is_taken() {
        let ids = [10, 11, 12];
        let present = [Some(0), Some(1), Some(2)];
        let swapped = [Some(1), Some(0), Some(2)];
        assert_eq!(as_map(&ids, &ids, &swapped, &present), "10=11,11=10");
        // by their order those not named would not go where they are
        let missing = [Some(0), None, Some(1)];
        let map = as_map(&ids, &ids[..2], &missing, &[Some(0), Some(1), None]);
        let entries: Vec<_> = map.split(',').map(|e| map_entry(e).unwrap()).collect();
        assert_eq!(partners(&ids, &ids[..2], &entries).unwrap(), missing);
        // two exchanged by --map already, and two more that are to be
        let ids = [10, 11, 12, 13];
        let present = [Some(1), Some(0), Some(2), Some(3)];
        let found = [Some(1), Some(0), Some(3), Some(2)];
        let map = as_map(&ids, &ids, &found, &present);
        assert_eq!(map, "10=11,11=10,12=13,13=12");
    }
}

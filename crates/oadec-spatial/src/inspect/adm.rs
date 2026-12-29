//! An ADM BWF file: the graph of ids from the programme to the audio columns
//! (ITU-R BS.2076, EBU Tech 3285 supplement 7 for `chna`), and the blocks of
//! each channel on the clock of the audio. The `axml` chunk is read as it
//! comes; of a block only its place in time is kept, until the next.

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::io::{BufReader, Read, Seek, SeekFrom};

use oadec_emdf::oamd::BedChannel;

use super::audio::{self, Place};
use super::xml::{Stop, Token, Xml};
use super::{
    CheckError, Finding, Format, MAX_ELEMENTS, MAX_ID, MAX_METADATA, MAX_REFERENCES, MAX_STEPS,
    Report, Rule, damf, quoted, read_up_to, reading, too_many, unsupported,
};
use crate::program::DAMF_BED_ORDER;

/// The elements of the graph.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Kind {
    Programme,
    Content,
    Object,
    Pack,
    Channel,
    Stream,
    Track,
    Uid,
}

/// Each kind, its element, and the attribute that has its id. The element
/// that refers to one is named `<element>IDRef`, and `audioTrackUIDRef`.
const KINDS: [(Kind, &str, &str); 8] = [
    (Kind::Programme, "audioProgramme", "audioProgrammeID"),
    (Kind::Content, "audioContent", "audioContentID"),
    (Kind::Object, "audioObject", "audioObjectID"),
    (Kind::Pack, "audioPackFormat", "audioPackFormatID"),
    (Kind::Channel, "audioChannelFormat", "audioChannelFormatID"),
    (Kind::Stream, "audioStreamFormat", "audioStreamFormatID"),
    (Kind::Track, "audioTrackFormat", "audioTrackFormatID"),
    (Kind::Uid, "audioTrackUID", "UID"),
];

fn element_of(kind: Kind) -> &'static str {
    KINDS[kind as usize].1
}

/// The kind an element named `name` refers to.
fn referred(name: &str) -> Option<Kind> {
    let name = name.strip_suffix("Ref")?;
    let name = name
        .strip_suffix("ID")
        .filter(|n| *n != "audioTrackU")
        .unwrap_or(name);
    KINDS.iter().find(|(_, n, _)| *n == name).map(|k| k.0)
}

/// An id as it is compared: its digits are hexadecimal, in either case. No
/// more is kept than tells the ids of any ADM version apart.
fn id_of(text: &str) -> String {
    let id = text.trim().chars().take(MAX_ID);
    id.map(|c| c.to_ascii_lowercase()).collect()
}

/// Whether the id is of the common definitions (BS.2076 clause 6: numbers to
/// 0x0FFF), which are not in the file.
fn is_common(id: &str) -> bool {
    let digits = ["ap_", "ac_", "as_", "at_"]
        .iter()
        .find_map(|start| id.strip_prefix(start))
        .and_then(|rest| rest.get(4..8));
    digits.is_some_and(|d| u16::from_str_radix(d, 16).is_ok_and(|n| n <= 0x0FFF))
}

/// The type definition of a pack or a channel format, by the four digits that
/// its `typeLabel` and its id have for it.
fn type_of(digits: &str) -> &'static str {
    match digits {
        "0001" => "DirectSpeakers",
        "0002" => "Matrix",
        "0003" => "Objects",
        "0004" => "HOA",
        "0005" => "Binaural",
        _ => "",
    }
}

/// The track UID that stands for silence and has no audio column.
const SILENT: &str = "atu_00000000";

/// How far apart, in nanoseconds, two printed times may be and still be the
/// same: one unit of the fifth decimal, the last the ADM times of the Dolby
/// tools and oadec have. It is under a sample at 48 kHz (20.8 µs).
const ROUNDING: i64 = 10_000;

/// Two times this near are one: a fraction in samples is not a whole number of
/// nanoseconds.
const SAME: i64 = 2;

/// A time in nanoseconds: `hh:mm:ss.fffff`, or with a fraction of a second in
/// samples, `hh:mm:ss.nnnnnSddddd` (BS.2076-2).
fn time(text: &str) -> Option<i64> {
    let digits = |t: &str, most: usize| {
        (!t.is_empty() && t.len() <= most && t.bytes().all(|b| b.is_ascii_digit()))
            .then(|| t.parse::<i64>().ok())
            .flatten()
    };
    let (whole, fraction) = text.split_once('.').unwrap_or((text, "0"));
    let mut parts = whole.split(':');
    let (h, m, s) = (parts.next()?, parts.next()?, parts.next()?);
    if parts.next().is_some() {
        return None;
    }
    let (h, m, s) = (digits(h, 4)?, digits(m, 2)?, digits(s, 2)?);
    let nanos = match fraction.split_once('S') {
        Some((n, d)) => {
            let (n, d) = (digits(n, 9)?, digits(d, 9)?);
            if n >= d {
                return None;
            }
            // under 1e18
            (n * 1_000_000_000 + d / 2) / d
        }
        None => digits(fraction, 18).map(|_| {
            let nine: String = fraction.chars().chain("00000000".chars()).take(9).collect();
            nine.parse().expect("nine digits")
        })?,
    };
    (m < 60 && s < 60).then_some(((h * 60 + m) * 60 + s) * 1_000_000_000 + nanos)
}

/// A time as a message says it.
fn said(nanos: i64) -> String {
    let at = nanos.unsigned_abs().div_ceil(1000);
    let seconds = at / 1_000_000;
    format!(
        "{}{:02}:{:02}:{:02}.{:06}",
        if nanos < 0 { "-" } else { "" },
        seconds / 3600,
        seconds / 60 % 60,
        seconds % 60,
        at % 1_000_000
    )
}

/// An element of the graph.
#[derive(Debug)]
struct Node {
    line: u64,
    /// The ids it refers to, by kind, and those of a kind in the order of the
    /// file.
    references: Vec<(Kind, String)>,
    /// `typeDefinition`, or the name `typeLabel` stands for.
    type_name: String,
    /// `sampleRate` and `bitDepth` of a track UID.
    rate: Option<String>,
    bits: Option<String>,
    /// `start` and `duration` of an object.
    start: Option<i64>,
    duration: Option<i64>,
    blocks: Blocks,
}

/// The blocks of a channel, in order.
#[derive(Debug, Default)]
struct Blocks {
    count: u64,
    /// The start of the last block; the end of it, `None` where it has no
    /// duration and lasts as long as the object.
    last: i64,
    end: Option<i64>,
    label: Option<String>,
}

/// The block being read.
#[derive(Debug, Default)]
struct Block {
    line: u64,
    start: Option<String>,
    duration: Option<String>,
    /// Which of [`COORDINATES`] its positions give.
    given: [bool; 4],
}

/// What says where an object is: the first two, or the last two.
const COORDINATES: [&str; 4] = ["X", "Y", "azimuth", "elevation"];

type Graph = BTreeMap<(Kind, String), Node>;

fn finding(rule: Rule, line: u64, id: &str, message: impl Into<String>) -> Finding {
    Finding::new(rule, "axml", message).line(line).element(id)
}

/// Checks an ADM BWF file.
///
/// # Errors
/// As [`super::check`].
pub fn check_adm(mut file: impl Read + Seek) -> Result<Report, CheckError> {
    let mut report = Report::new(Format::Adm);
    let wave = audio::read_wave(&mut file, &mut report)?;
    let Some((at, length)) = wave.axml else {
        return Err(unsupported(
            "the WAVE file has no axml chunk: it is no ADM BWF file",
        ));
    };
    if length > MAX_METADATA {
        return Err(too_many("bytes of the axml chunk", MAX_METADATA));
    }
    let failed = reading("axml chunk");
    let mut head = [0; 4];
    file.seek(SeekFrom::Start(at)).map_err(&failed)?;
    read_up_to(&mut (&mut file).take(length), &mut head).map_err(&failed)?;
    if matches!(
        head,
        [0xFF, 0xFE, ..]
            | [0xFE, 0xFF, ..]
            | [b'<', 0, ..]
            | [0, b'<', 0, _]
            | [0, 0, 0, b'<']
            | [0, 0, 0xFE, 0xFF]
    ) {
        return Err(unsupported(
            "the axml chunk is in UTF-16 or UTF-32, and UTF-8 is read",
        ));
    }
    file.seek(SeekFrom::Start(at)).map_err(&failed)?;
    let axml = BufReader::with_capacity(1 << 16, (&mut file).take(length));
    let mut xml = Xml::new(axml);
    let mut graph = Graph::new();
    match read_graph(&mut xml, &mut graph, &mut report) {
        Ok(()) => {}
        // what the rest would have said is not known: nothing is held to it
        Err(Stop::Malformed(why)) => {
            report.add(
                Finding::new(
                    Rule::Syntax,
                    "axml",
                    format!("it does not read as XML from here on: {why}"),
                )
                .line(xml.line),
            );
            return Ok(report);
        }
        Err(Stop::Failed(e)) => return Err(e),
    }
    let columns = read_chna(&mut file, wave.chna, &mut graph, &mut report)?;
    check_graph(&graph, &mut report);
    check_columns(&graph, columns.as_ref(), wave.bits, &mut report);
    check_objects(&graph, &columns.unwrap_or_default(), &mut report)?;
    Ok(report)
}

/// Reads the elements under `audioFormatExtended` into `graph`.
fn read_graph(
    xml: &mut Xml<impl std::io::BufRead>,
    graph: &mut Graph,
    report: &mut Report,
) -> Result<(), Stop> {
    // how deep the reader is in the elements that hold the graph, in an
    // element of it, and in a block
    let mut inside = 0usize;
    let mut node: Option<(Kind, String, Node)> = None;
    let mut block: Option<Block> = None;
    let mut coordinate = String::new();
    let mut references = 0;
    let mut formats = 0;
    loop {
        match xml.next()? {
            Token::Eof => break,
            Token::Start if inside == 0 => {
                if xml.name() == "audioFormatExtended" {
                    inside = 1;
                    formats += 1;
                }
            }
            Token::Start => {
                inside += 1;
                match (&mut node, inside) {
                    (None, 2) => node = started(xml, report)?,
                    (Some((Kind::Channel, ..)), 3) if xml.name() == "audioBlockFormat" => {
                        block = Some(Block {
                            line: xml.line,
                            start: xml.attribute("rtime").map(str::to_owned),
                            duration: xml.attribute("duration").map(str::to_owned),
                            ..Block::default()
                        });
                    }
                    (Some(_), 4) if block.is_some() && xml.name() == "position" => {
                        coordinate = xml.attribute("coordinate").unwrap_or_default().to_owned();
                    }
                    _ => {}
                }
            }
            Token::End if inside == 0 => {}
            Token::End => {
                inside -= 1;
                let Some((kind, id, held)) = &mut node else {
                    continue;
                };
                match (inside, &mut block) {
                    (1, _) => {
                        let (kind, id, mut held) = node.take().expect("an element was open");
                        held.references.sort_by_key(|(kind, _)| *kind);
                        if graph.len() == MAX_ELEMENTS {
                            return Err(too_many("elements of the ADM graph", MAX_ELEMENTS).into());
                        }
                        let line = held.line;
                        if graph.insert((kind, id.clone()), held).is_some() {
                            report.add(finding(
                                Rule::DuplicateId,
                                line,
                                &id,
                                format!("it is not the first {} of this id", element_of(kind)),
                            ));
                        }
                    }
                    (2, Some(_)) => {
                        let block = block.take().expect("a block was open");
                        take_block(id, held, &block, report);
                    }
                    (2, None) => {
                        if let Some(to) = referred(xml.name()) {
                            references += 1;
                            if references > MAX_REFERENCES {
                                return Err(too_many(
                                    "references of the ADM graph",
                                    MAX_REFERENCES,
                                )
                                .into());
                            }
                            held.references.push((to, id_of(&xml.text()?)));
                        }
                    }
                    (3, Some(block)) if *kind == Kind::Channel => match xml.name() {
                        "position" => {
                            let number = xml.text()?.parse::<f64>().is_ok_and(f64::is_finite);
                            let which = COORDINATES.iter().position(|c| *c == coordinate);
                            if let Some(which) = which {
                                block.given[which] |= number;
                            }
                        }
                        "speakerLabel" if held.blocks.label.is_none() => {
                            held.blocks.label = Some(xml.text()?);
                        }
                        _ => {}
                    },
                    _ => {}
                }
            }
        }
    }
    if formats == 0 {
        return Err(unsupported(
            "the axml chunk has no audioFormatExtended element: it is no ADM BWF file",
        )
        .into());
    }
    if formats > 1 {
        report.add(Finding::new(
            Rule::Chain,
            "axml",
            format!("it has {formats} audioFormatExtended elements, and takes one"),
        ));
    }
    Ok(())
}

/// The element of the graph whose start tag was just read, if it is one.
fn started(
    xml: &Xml<impl std::io::BufRead>,
    report: &mut Report,
) -> Result<Option<(Kind, String, Node)>, Stop> {
    let Some((kind, name, key)) = KINDS.iter().find(|(_, name, _)| *name == xml.name()) else {
        return Ok(None);
    };
    let id = id_of(xml.attribute(key).unwrap_or_default());
    if id.is_empty() {
        report.add(
            Finding::new(Rule::Value, "axml", format!("an {name} has no {key}")).line(xml.line),
        );
    }
    let mut clock = |name: &str| {
        let text = xml.attribute(name)?;
        let read = time(text);
        if read.is_none() {
            report.add(finding(
                Rule::Value,
                xml.line,
                &id,
                format!("{name} is {}, which is no time", quoted(text)),
            ));
        }
        read
    };
    let object = *kind == Kind::Object;
    let (start, duration) = if object {
        (clock("start"), clock("duration"))
    } else {
        (None, None)
    };
    let kept = |name: &str| xml.attribute(name).map(|v| v.chars().take(32).collect());
    let type_name = xml.attribute("typeDefinition").unwrap_or_else(|| {
        let label = xml.attribute("typeLabel");
        type_of(label.or_else(|| id.get(3..7)).unwrap_or_default())
    });
    if matches!(kind, Kind::Pack | Kind::Channel) && type_name == "Matrix" {
        return Err(unsupported(format!(
            "line {} of the axml chunk: an {name} of the type Matrix, which is not checked",
            xml.line
        ))
        .into());
    }
    let node = Node {
        line: xml.line,
        references: Vec::new(),
        type_name: type_name.chars().take(32).collect(),
        rate: kept("sampleRate"),
        bits: kept("bitDepth"),
        start,
        duration,
        blocks: Blocks::default(),
    };
    Ok(Some((*kind, id, node)))
}

/// Holds a block to the one before it.
fn take_block(id: &str, node: &mut Node, block: &Block, report: &mut Report) {
    let blocks = &mut node.blocks;
    blocks.count += 1;
    let n = blocks.count;
    let objects = node.type_name == "Objects";
    if objects {
        report.events += 1;
        if !matches!(block.given, [true, true, ..] | [.., true, true]) {
            report.add(finding(
                Rule::NoPosition,
                block.line,
                id,
                format!("block {n} has no position"),
            ));
        }
    }
    let mut clock = |name: &str, text: &Option<String>| {
        let text = text.as_deref()?;
        let read = time(text);
        if read.is_none() {
            report.add(finding(
                Rule::Value,
                block.line,
                id,
                format!("{name} of block {n} is {}, which is no time", quoted(text)),
            ));
        }
        read
    };
    let start = clock("rtime", &block.start);
    let duration = clock("duration", &block.duration);
    let before = if n == 1 { Some(0) } else { blocks.end };
    // times that are not given add up, and no audio is as long as this
    let from = start
        .unwrap_or_else(|| before.unwrap_or(blocks.last))
        .min(1 << 60);
    match before {
        // the block before has no duration, or this one no start
        _ if n > 1 && (before.is_none() || block.start.is_none()) => report.add(finding(
            Rule::Value,
            block.line,
            id,
            format!(
                "block {n} of several, and the time between it and the one before is not given"
            ),
        )),
        Some(before) => {
            let apart = from - before;
            let (rule, words) = if apart < 0 {
                (Rule::Overlap, "before the end of the one before it")
            } else {
                (Rule::Gap, "after the end of what is before it")
            };
            if apart.abs() > ROUNDING {
                report.add(finding(
                    rule,
                    block.line,
                    id,
                    format!(
                        "block {n} starts at {}, {} {words}",
                        said(from),
                        said(apart.abs())
                    ),
                ));
            } else if apart.abs() > SAME {
                report.rounded_ends += 1;
            }
        }
        None => {}
    }
    blocks.last = from;
    blocks.end = duration.map(|d| from + d);
}

/// The audio columns by number, from 1, each with the track UIDs on it.
type Columns = BTreeMap<u32, Vec<String>>;

/// Reads `chna`: which column of the audio each track UID is, `None` without
/// the chunk. The track and the pack it gives a UID whose element names none
/// are put into `graph`.
fn read_chna(
    file: &mut (impl Read + Seek),
    place: Option<Place>,
    graph: &mut Graph,
    report: &mut Report,
) -> Result<Option<Columns>, CheckError> {
    let mut columns = Columns::new();
    let chna = |rule, message: String| Finding::new(rule, "chna", message);
    let Some((at, length)) = place else {
        report.add(chna(
            Rule::Chain,
            "there is no chna chunk, which says the audio column of each track UID".into(),
        ));
        return Ok(None);
    };
    if length < 4 {
        report.add(chna(
            Rule::AudioSize,
            format!("it has {length} bytes, and its head alone takes 4"),
        ));
        return Ok(Some(columns));
    }
    let entries = (length - 4) / 40;
    if entries > MAX_ELEMENTS as u64 {
        return Err(too_many("track UIDs of the chna chunk", MAX_ELEMENTS));
    }
    let mut bytes = vec![0; 4 + entries as usize * 40];
    file.seek(SeekFrom::Start(at))
        .and_then(|_| read_up_to(&mut file.take(length), &mut bytes))
        .map_err(reading("chna chunk"))?;
    let uids = u16::from_le_bytes([bytes[2], bytes[3]]);
    if u64::from(uids) > entries {
        report.add(chna(
            Rule::Chain,
            format!("it says {uids} track UIDs and has room for {entries}"),
        ));
    }
    let mut seen = BTreeSet::new();
    for entry in bytes[4..]
        .as_chunks::<40>()
        .0
        .iter()
        .take(usize::from(uids))
    {
        let column = u32::from(u16::from_le_bytes([entry[0], entry[1]]));
        // zeros and, in files of other tools, spaces fill a field
        let text = |from: usize, to: usize| {
            id_of(String::from_utf8_lossy(&entry[from..to]).trim_end_matches('\0'))
        };
        let (uid, track, pack) = (text(2, 14), text(14, 28), text(28, 39));
        if column == 0 {
            continue; // an entry kept free
        }
        let at = |rule, message| chna(rule, message).element(&uid);
        if column > report.channels.unwrap_or(u32::MAX) {
            report.add(at(
                Rule::ColumnMissing,
                format!("it is on column {column}, which the audio does not have"),
            ));
        }
        if !seen.insert(uid.clone()) {
            report.add(at(Rule::DuplicateId, "it has a second entry".into()));
            columns.entry(column).or_default().push(uid);
            continue;
        }
        match graph.get_mut(&(Kind::Uid, uid.clone())) {
            None => report.add(at(
                Rule::Chain,
                "the axml chunk has no audioTrackUID of this id".into(),
            )),
            Some(node) => {
                for (what, kinds, said) in [
                    ("track", [Kind::Track, Kind::Channel], &track),
                    ("pack", [Kind::Pack, Kind::Pack], &pack),
                ] {
                    let mut refers = node.references.iter().filter(|(k, _)| kinds.contains(k));
                    let first = refers.next();
                    // a channel format stands here as `AC_xxxxxxxx_00`
                    let bare = said.strip_suffix("_00").unwrap_or(said);
                    if said.is_empty() {
                        continue;
                    }
                    let Some((_, first)) = first else {
                        let kind = kinds[usize::from(said.starts_with("ac_"))];
                        let id = if kind == Kind::Channel { bare } else { said };
                        let at = node.references.partition_point(|(k, _)| *k <= kind);
                        node.references.insert(at, (kind, id.to_owned()));
                        continue;
                    };
                    if first != bare && first != said {
                        report.add(at(
                            Rule::Chain,
                            format!(
                                "it is of the {what} {} here, and of {} in the axml chunk",
                                quoted(said),
                                quoted(first)
                            ),
                        ));
                    }
                }
            }
        }
        columns.entry(column).or_default().push(uid);
    }
    Ok(Some(columns))
}

/// Follows every reference, and finds what nothing leads to.
fn check_graph(graph: &Graph, report: &mut Report) {
    for ((_, id), node) in graph {
        for (kind, to) in &node.references {
            if !graph.contains_key(&(*kind, to.clone()))
                && !is_common(to)
                && !(*kind == Kind::Uid && to == SILENT)
            {
                report.add(finding(
                    Rule::Chain,
                    node.line,
                    id,
                    format!(
                        "it refers to the {} {}, which is not in the file",
                        element_of(*kind),
                        quoted(to)
                    ),
                ));
            }
        }
    }
    // from the programmes to the track UIDs
    let programmes = graph.keys().filter(|(k, _)| *k == Kind::Programme);
    let mut reached: BTreeSet<_> = programmes.collect();
    if reached.is_empty() {
        report.add(Finding::new(
            Rule::Unreached,
            "axml",
            "there is no audioProgramme: a reader can play all there is, or nothing",
        ));
        return;
    }
    let mut open: Vec<_> = reached.iter().copied().collect();
    while let Some(key) = open.pop() {
        for (kind, id) in &graph[key].references {
            if matches!(kind, Kind::Content | Kind::Object | Kind::Uid)
                && let Some((to, _)) = graph.get_key_value(&(*kind, id.clone()))
                && reached.insert(to)
            {
                open.push(to);
            }
        }
    }
    for (key, node) in graph {
        if matches!(key.0, Kind::Content | Kind::Object | Kind::Uid) && !reached.contains(key) {
            report.add(finding(
                Rule::Unreached,
                node.line,
                &key.1,
                format!(
                    "no audioProgramme leads to this {}: it is not played with any",
                    element_of(key.0)
                ),
            ));
        }
    }
}

/// The channel formats the packs of a file have.
struct Packs<'a> {
    graph: &'a Graph,
    /// Those of a pack and of the packs in it, in order, one that is there
    /// twice twice; `None` where one of the packs is not in the file.
    channels: BTreeMap<&'a str, Option<Vec<&'a str>>>,
    /// The references followed.
    steps: usize,
}

impl<'a> Packs<'a> {
    fn step(&mut self, more: usize) -> Result<(), CheckError> {
        self.steps += more;
        if self.steps > MAX_STEPS {
            return Err(too_many(
                "steps from the packs of the ADM graph to their channels",
                MAX_STEPS,
            ));
        }
        Ok(())
    }

    /// The channel formats of `pack`. It is followed once, whoever asks.
    fn channels_in(&mut self, pack: &'a str) -> Result<Option<&[&'a str]>, CheckError> {
        if !self.channels.contains_key(pack) {
            let channels = self.follow(pack)?;
            self.channels.insert(pack, channels);
        }
        Ok(self.channels[pack].as_deref())
    }

    fn follow(&mut self, pack: &'a str) -> Result<Option<Vec<&'a str>>, CheckError> {
        let mut channels = Vec::new();
        let mut seen = BTreeSet::from([pack]);
        let mut open = vec![pack];
        while let Some(pack) = open.pop() {
            let Some(node) = self.graph.get(&(Kind::Pack, pack.to_owned())) else {
                return Ok(None);
            };
            self.step(1 + node.references.len())?;
            channels.extend(node.of(Kind::Channel).iter().map(|(_, id)| id.as_str()));
            let packs = node.of(Kind::Pack).iter().map(|(_, id)| id.as_str());
            open.extend(packs.filter(|id| seen.insert(id)));
        }
        channels.sort_unstable();
        Ok(Some(channels))
    }

    /// The channel formats of all `packs`, in order. A pack can be there
    /// several times, with audio of its own each time.
    fn channels_of(&mut self, packs: &[&'a str]) -> Result<Option<Cow<'_, [&'a str]>>, CheckError> {
        if let [pack] = packs {
            return Ok(self.channels_in(pack)?.map(Cow::Borrowed));
        }
        let mut all = Vec::new();
        for pack in packs {
            let Some(channels) = self.channels_in(pack)? else {
                return Ok(None);
            };
            all.extend_from_slice(channels);
            let more = channels.len();
            self.step(more)?;
        }
        all.sort_unstable();
        Ok(Some(Cow::Owned(all)))
    }
}

/// How many times `id` is in `ids`, which are in order.
fn times(ids: &[&str], id: &str) -> usize {
    ids.partition_point(|i| *i <= id) - ids.partition_point(|i| *i < id)
}

impl Node {
    /// Its references to a `kind`.
    fn of(&self, kind: Kind) -> &[(Kind, String)] {
        let start = self.references.partition_point(|(k, _)| *k < kind);
        let end = self.references.partition_point(|(k, _)| *k <= kind);
        &self.references[start..end]
    }
}

/// The first reference of `node` to a `kind`.
fn first(node: &Node, kind: Kind) -> Option<&String> {
    node.of(kind).first().map(|(_, id)| id)
}

/// The channel format a track UID leads to, by its track and stream format or
/// by itself (BS.2076-2). An error where the way ends; `Ok(None)` where it
/// goes into the common definitions, or ends at a reference told already.
fn channel_of<'a>(graph: &'a Graph, uid: &'a Node) -> Result<Option<&'a str>, &'static str> {
    if let Some(channel) = first(uid, Kind::Channel) {
        return Ok(Some(channel));
    }
    let track = first(uid, Kind::Track).ok_or("audioTrackFormat")?;
    let Some(track) = graph.get(&(Kind::Track, track.clone())) else {
        return Ok(None);
    };
    let stream = first(track, Kind::Stream).ok_or("audioStreamFormat")?;
    let Some(stream) = graph.get(&(Kind::Stream, stream.clone())) else {
        return Ok(None);
    };
    let channel = first(stream, Kind::Channel).ok_or("audioChannelFormat")?;
    Ok(Some(channel))
}

/// Holds the track UIDs and the audio columns to each other; `columns` is
/// `None` where nothing says which is whose.
fn check_columns(graph: &Graph, columns: Option<&Columns>, bits: Option<u16>, report: &mut Report) {
    let placed: Option<BTreeSet<_>> = columns.map(|c| c.values().flatten().collect());
    let uids = graph.iter().filter(|((k, _), _)| *k == Kind::Uid);
    for ((_, id), node) in uids {
        if placed.as_ref().is_some_and(|p| !p.contains(id)) && id != SILENT {
            report.add(finding(
                Rule::ColumnMissing,
                node.line,
                id,
                "the chna chunk gives this track UID no audio column",
            ));
        }
        let differs = |said: &Option<String>, is: u32| {
            said.as_deref()
                .filter(|s| s.trim().parse() != Ok(is))
                .map(quoted)
        };
        if let Some(rate) = report.sample_rate
            && let Some(said) = differs(&node.rate, rate)
        {
            report.add(finding(
                Rule::RateMismatch,
                node.line,
                id,
                format!("sampleRate is {said}, and the audio is at {rate} Hz"),
            ));
        }
        if let Some(bits) = bits
            && let Some(said) = differs(&node.bits, u32::from(bits))
        {
            report.add(finding(
                Rule::AudioFormat,
                node.line,
                id,
                format!("bitDepth is {said}, and the audio has {bits} bits"),
            ));
        }
        if let Err(end) = channel_of(graph, node) {
            report.add(finding(
                Rule::Chain,
                node.line,
                id,
                format!("the way from it to its audioChannelFormat ends: no {end} is given"),
            ));
        }
    }
    let Some(columns) = columns else {
        return;
    };
    for column in 1..=report.channels.unwrap_or_default() {
        match columns.get(&column).map_or(0, Vec::len) {
            0 => report.add(Finding::new(
                Rule::ColumnUnused,
                "chna",
                format!("no track UID is on audio column {column}"),
            )),
            1 => {}
            n => report.add(Finding::new(
                Rule::ColumnShared,
                "chna",
                format!("{n} track UIDs are on audio column {column}"),
            )),
        }
    }
}

/// The bed channel a speaker label names: the labels of the Dolby Atmos
/// master ADM profile, `RC_Lss`, and those of its 5.1 surrounds.
fn labelled(label: &str) -> Option<BedChannel> {
    let name = label.strip_prefix("RC_").unwrap_or(label);
    let name = match name {
        "Ls" => "Lss",
        "Rs" => "Rss",
        name => name,
    };
    let mut order = DAMF_BED_ORDER.into_iter();
    order.find(|ch| crate::program::damf_channel_name(*ch) == name)
}

/// Holds each object to its pack, its blocks and the audio, and the beds to
/// that of 7.1.2.
fn check_objects(graph: &Graph, columns: &Columns, report: &mut Report) -> Result<(), CheckError> {
    let mut column_of = BTreeMap::new();
    for (column, uids) in columns {
        for uid in uids {
            column_of.entry(uid.as_str()).or_insert(*column);
        }
    }
    // the end of the audio, and the time from which on a printed start is of
    // no sample before it
    let audio = report.frames.zip(report.sample_rate.filter(|r| *r > 0));
    let audio = audio.and_then(|(frames, rate)| {
        let end = u128::from(frames) * 1_000_000_000 / u128::from(rate);
        let half = (500_000_000 / i64::from(rate)).max(1);
        let end = i64::try_from(end).ok()?;
        Some((
            end,
            if half > ROUNDING / 2 {
                end - half
            } else {
                end + ROUNDING / 2
            },
        ))
    });
    let mut known = Packs {
        graph,
        channels: BTreeMap::new(),
        steps: 0,
    };
    let mut bed = Vec::new();
    for ((_, id), object) in graph.iter().filter(|((k, _), _)| *k == Kind::Object) {
        let start = object.start.unwrap_or_default();
        if let (Some((end, _)), Some(duration)) = (audio, object.duration)
            && start + duration > end + ROUNDING
        {
            report.add(finding(
                Rule::BeyondEnd,
                object.line,
                id,
                format!(
                    "the object ends at {}, and the audio at {}",
                    said(start + duration),
                    said(end)
                ),
            ));
        }
        // of one without a duration there is no end to hold to the audio
        let late = object.duration.is_none()
            && audio.is_some_and(|(_, late)| object.start.is_some_and(|start| start >= late));
        if late {
            report.add(finding(
                Rule::BeyondEnd,
                object.line,
                id,
                format!(
                    "the object starts at {}, and the audio is over",
                    said(start)
                ),
            ));
        }
        let audio = audio.filter(|_| !late);
        let uids = object.of(Kind::Uid);
        let packs = object.of(Kind::Pack).iter().map(|(_, id)| id.as_str());
        let packs: Vec<_> = packs.collect();
        if packs.is_empty() {
            if !uids.is_empty() {
                report.add(finding(
                    Rule::Chain,
                    object.line,
                    id,
                    "it has track UIDs and no audioPackFormat",
                ));
            }
            continue;
        }
        // the channels of its packs and its track UIDs are one to one (BS.2127
        // clause 5.2.6.3), the silent UID being any that is left
        let channels = known.channels_of(&packs)?;
        let mut taken = BTreeMap::new();
        let count = channels.as_ref().map(|c| c.len());
        if let Some(count) = count.filter(|count| *count != uids.len()) {
            report.add(finding(
                Rule::Chain,
                object.line,
                id,
                format!(
                    "it has {} track UIDs, and its packs {count} channels",
                    uids.len(),
                ),
            ));
        }
        let speakers = packs.iter().all(|pack| {
            let known = graph.get(&(Kind::Pack, (*pack).to_owned()));
            let digits = pack.get(3..7).unwrap_or_default();
            known.map_or(type_of(digits), |p| &p.type_name) == "DirectSpeakers"
        });
        report.objects += usize::from(!speakers);
        for (_, uid) in uids {
            let Some(node) = graph.get(&(Kind::Uid, uid.clone())) else {
                continue;
            };
            let Ok(Some(channel)) = channel_of(graph, node) else {
                continue;
            };
            let words = match channels.as_ref().map(|c| times(c, channel)) {
                None => None,
                Some(0) => Some("is in no pack of"),
                Some(there) => {
                    let taken = taken.entry(channel).or_insert(0);
                    *taken += 1;
                    (*taken > there).then_some("other track UIDs take already in")
                }
            };
            if let Some(words) = words {
                report.add(finding(
                    Rule::Chain,
                    node.line,
                    uid,
                    format!(
                        "it leads to the channel {}, which {words} {id}",
                        quoted(channel)
                    ),
                ));
                continue;
            }
            let Some(format) = graph.get(&(Kind::Channel, channel.to_owned())) else {
                continue;
            };
            check_blocks(channel, format, object, audio, report);
            if format.type_name == "DirectSpeakers" {
                let label = format.blocks.label.clone().unwrap_or_default();
                bed.push((column_of.get(uid.as_str()).copied(), label));
            }
        }
    }
    bed.sort_by_key(|(column, _)| *column);
    let channels: Vec<_> = bed.iter().map(|(_, label)| labelled(label)).collect();
    report.bed = bed.into_iter().map(|(_, label)| label).collect();
    damf::check_bed(&channels, report, "axml");
    let ranks = channels.iter().flatten();
    let ranks: Vec<_> = ranks
        .map(|ch| DAMF_BED_ORDER.iter().position(|c| c == ch))
        .collect();
    if ranks.windows(2).any(|w| w[0] >= w[1]) {
        report.add(Finding::new(
            Rule::AdmBedOrder,
            "chna",
            format!(
                "the bed channels are on the audio columns in the order {}",
                quoted(&report.bed.join(" "))
            ),
        ));
    }
    Ok(())
}

/// Holds the blocks of a channel to the object they play in.
fn check_blocks(
    id: &str,
    format: &Node,
    object: &Node,
    audio: Option<(i64, i64)>,
    report: &mut Report,
) {
    let blocks = &format.blocks;
    if blocks.count == 0 {
        if format.type_name == "Objects" {
            report.add(finding(
                Rule::NoPosition,
                format.line,
                id,
                "the channel has no block, so nothing says where it is",
            ));
        }
        return;
    }
    let start = object.start.unwrap_or_default();
    if let Some((end, late)) = audio
        && start + blocks.last >= late
    {
        report.add(finding(
            Rule::BeyondEnd,
            format.line,
            id,
            format!(
                "its last block starts at {}, and the audio ends at {}",
                said(start + blocks.last),
                said(end)
            ),
        ));
        return;
    }
    let Some(ends) = blocks.end else {
        return;
    };
    // an object without a duration plays to the end of the audio
    let Some(until) = object
        .duration
        .or_else(|| audio.map(|(end, _)| end - start))
    else {
        return;
    };
    let apart = ends - until;
    if apart.abs() > ROUNDING {
        report.add(finding(
            if apart > 0 {
                Rule::BeyondEnd
            } else {
                Rule::Gap
            },
            format.line,
            id,
            format!(
                "its last block ends at {}, and its object at {}",
                said(ends),
                said(until)
            ),
        ));
    } else if apart.abs() > SAME {
        report.rounded_ends += 1;
    }
}

//! A DAMF set: the `.atmos` header, the events of `.atmos.metadata` and the
//! CAF beside them. The two text files are YAML; what is read is the part of
//! it the Dolby tools and oadec write, block mappings and lists of plain or
//! quoted values, and anything else of YAML is refused by name.

use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, btree_map};
use std::io::{BufRead, BufReader, Read, Seek};
use std::ops::Range;

use oadec_emdf::oamd::BedChannel;

use super::budget::{Budget, allocated, entry, list_of};
use super::{
    CheckError, Finding, Format, Held, MAX_DEPTH, MAX_ELEMENTS, MAX_FIELDS, MAX_HEADER, MAX_HELD,
    MAX_LINE, MAX_METADATA, MAX_SAMPLE_FIELDS, MAX_VALUE, Report, Rule, audio, quoted, reading,
    too_many, unsupported,
};
use crate::damf::DAMF_FRAME_RATES;
use crate::program::{DAMF_BED_ORDER, STANDARD_BED, damf_channel_name};

/// A line of the form `key: value`.
#[derive(Debug)]
struct Row<'a> {
    line: u64,
    /// The column of the line, and of its key.
    indent: usize,
    column: usize,
    /// A `- ` stands before the key: a list item begins.
    item: bool,
    key: &'a str,
    value: Cow<'a, str>,
}

/// What a line is.
#[derive(Debug)]
enum Line<'a> {
    Row(Row<'a>),
    /// It is neither a field nor empty: its number, and why.
    Bad(u64, &'static str),
}

/// The lines of a YAML file, one held at a time.
#[derive(Debug)]
struct Lines<R> {
    from: R,
    /// The file, for the errors.
    part: &'static str,
    bytes: Vec<u8>,
    text: String,
    number: u64,
    /// A field has been read: a document has begun.
    begun: bool,
    /// The mark after its document has been read.
    ended: bool,
    /// The column of the last key whose value can go on in the next line.
    open: Option<usize>,
}

/// Where the value after a key begins to be one: a colon ends the key only with
/// white space after it.
fn key_end(text: &str) -> Option<usize> {
    let ends = |at: &usize| matches!(text.as_bytes().get(at + 1), None | Some(b' ' | b'\t'));
    text.match_indices(':').map(|(at, _)| at).find(ends)
}

/// `text` without the comment after it.
fn uncommented(text: &str) -> &str {
    let begins = |at: &usize| *at == 0 || matches!(text.as_bytes()[at - 1], b' ' | b'\t');
    let comment = text.match_indices('#').map(|(at, _)| at).find(begins);
    text[..comment.unwrap_or(text.len())].trim_end()
}

impl<R: BufRead> Lines<R> {
    const fn new(from: R, part: &'static str) -> Self {
        Self {
            from,
            part,
            bytes: Vec::new(),
            text: String::new(),
            number: 0,
            begun: false,
            ended: false,
            open: None,
        }
    }

    /// Reads the next line into `self.bytes`; false at the end.
    fn read(&mut self) -> Result<bool, CheckError> {
        self.bytes.clear();
        let mut limited = (&mut self.from).take(MAX_LINE as u64 + 1);
        let read = limited
            .read_until(b'\n', &mut self.bytes)
            .map_err(reading(self.part))?;
        if read > MAX_LINE {
            return Err(too_many("bytes of a line of a DAMF file", MAX_LINE));
        }
        self.number += 1;
        if self.number == 1
            && matches!(
                *self.bytes,
                [0xFF, 0xFE, ..] | [0xFE, 0xFF, ..] | [_, 0, ..] | [0, ..]
            )
        {
            return Err(unsupported(format!(
                "the {} is not in UTF-8, which is read",
                self.part
            )));
        }
        Ok(read > 0)
    }

    fn next(&mut self) -> Result<Option<Line<'_>>, CheckError> {
        loop {
            if !self.read()? {
                return Ok(None);
            }
            self.text.clear();
            self.text.push_str(&String::from_utf8_lossy(&self.bytes));
            let text = self.text.trim_end();
            let text = match self.number {
                1 => text.trim_start_matches('\u{FEFF}'),
                _ => text,
            };
            let content = text.trim_start_matches(' ');
            if content.is_empty()
                || content.starts_with('#')
                || (!self.begun && content.starts_with('%'))
            {
                continue;
            }
            let mark = text.starts_with("---") || text.starts_with("...");
            if self.begun && !self.ended && uncommented(text) == "..." {
                self.ended = true;
                continue;
            }
            if mark || self.ended {
                if self.begun {
                    return Err(unsupported(format!(
                        "line {} of the {}: a second YAML document",
                        self.number, self.part
                    )));
                }
                continue;
            }
            break;
        }
        self.begun = true;
        let number = self.number;
        let text = self.text.trim_end().trim_start_matches('\u{FEFF}');
        let refused = |what: &str| {
            Err(unsupported(format!(
                "line {number} of the {}: {what} is YAML this reader does not take",
                self.part
            )))
        };
        let mut rest = text.trim_start_matches(' ');
        let indent = text.len() - rest.len();
        let mut column = indent;
        if rest.starts_with('\t') {
            return Ok(Some(Line::Bad(number, "a tab before the field")));
        }
        let open = self.open.take();
        let item = rest == "-" || rest.starts_with("- ") || rest.starts_with("-\t");
        if item {
            let after = rest[1..].trim_start_matches([' ', '\t']);
            column += rest.len() - after.len();
            rest = after;
            if rest.is_empty() || rest.starts_with('#') || rest.starts_with("- ") {
                return refused("a list item without a field on its line");
            }
        }
        let Some(end) = key_end(rest) else {
            return if item {
                refused("a list of values on lines of their own")
            } else if open.is_some_and(|key| indent > key) {
                refused("a value that goes on in another line than its key")
            } else {
                Ok(Some(Line::Bad(number, "no field: it has no colon")))
            };
        };
        let key = rest[..end].trim_end();
        if key.starts_with(['"', '\'', '{', '[', '?', '&', '*', '!']) {
            return refused("a key that is not a plain word");
        }
        if key.is_empty()
            || key.starts_with([']', '}', ',', '|', '>', '%', '@', '`'])
            || key.contains(|c: char| c.is_control() || c == char::REPLACEMENT_CHARACTER)
        {
            return Ok(Some(Line::Bad(number, "a field name that is no word")));
        }
        let raw = rest[end + 1..].trim_start();
        let value = match raw.as_bytes().first() {
            Some(b'\'' | b'"') => match unquoted(raw) {
                Ok(value) => Cow::Owned(value),
                Err(Quoted::Open) => {
                    return refused("a quoted value that does not end on its line");
                }
                Err(Quoted::Escape) => {
                    return Ok(Some(Line::Bad(
                        number,
                        "an escape between its quotes that YAML does not have",
                    )));
                }
                Err(Quoted::After) => {
                    return Ok(Some(Line::Bad(number, "text after a quoted value")));
                }
            },
            Some(b'&' | b'*' | b'!' | b'|' | b'>' | b'{' | b'%' | b'@' | b'`') => {
                return refused("such a value");
            }
            _ => {
                let plain = uncommented(raw);
                if plain.starts_with('[') && !plain.ends_with(']') {
                    return refused("a list that goes on in the next line");
                }
                if !plain.starts_with('[') {
                    self.open = Some(column);
                }
                Cow::Borrowed(plain)
            }
        };
        Ok(Some(Line::Row(Row {
            line: number,
            indent,
            column,
            item,
            key,
            value,
        })))
    }
}

/// Why a quoted value does not read.
#[derive(Debug)]
enum Quoted {
    /// It does not end.
    Open,
    /// A `\` with what none is followed by.
    Escape,
    /// Something but a comment is after it.
    After,
}

/// The value of `raw`, which begins with a quote.
fn unquoted(raw: &str) -> Result<String, Quoted> {
    let mut chars = raw.chars();
    let quote = chars.next();
    let mut out = String::new();
    loop {
        match chars.next().ok_or(Quoted::Open)? {
            c if Some(c) == quote => {
                let rest = chars.as_str();
                if c == '\'' && rest.starts_with(c) {
                    chars.next();
                    out.push(c);
                    continue;
                }
                // a comment has white space before it
                return if !rest.starts_with('#') && uncommented(rest).trim_start().is_empty() {
                    Ok(out)
                } else {
                    Err(Quoted::After)
                };
            }
            '\\' if quote == Some('"') => {
                let digits = match chars.next().ok_or(Quoted::Open)? {
                    'x' => 2,
                    'u' => 4,
                    'U' => 8,
                    c => {
                        // YAML 1.2.2 clause 5.7
                        out.push(match c {
                            '0' => '\0',
                            'a' => '\x07',
                            'b' => '\x08',
                            't' | '\t' => '\t',
                            'n' => '\n',
                            'v' => '\x0B',
                            'f' => '\x0C',
                            'r' => '\r',
                            'e' => '\x1B',
                            ' ' | '"' | '/' | '\\' => c,
                            'N' => '\u{85}',
                            '_' => '\u{A0}',
                            'L' => '\u{2028}',
                            'P' => '\u{2029}',
                            _ => return Err(Quoted::Escape),
                        });
                        continue;
                    }
                };
                let code: String = chars.by_ref().take(digits).collect();
                // `from_str_radix` takes a sign
                if code.len() != digits || !code.bytes().all(|b| b.is_ascii_hexdigit()) {
                    return Err(Quoted::Escape);
                }
                let code = u32::from_str_radix(&code, 16).ok();
                out.push(code.and_then(char::from_u32).ok_or(Quoted::Escape)?);
            }
            c => out.push(c),
        }
    }
}

/// The keys a row is under, from the outermost in.
#[derive(Debug, Default)]
struct Under(Vec<(usize, String)>);

impl Under {
    /// Where `row` is: the lists and mappings around it, by their column and
    /// key.
    fn of(&mut self, row: &Row) -> Result<&[(usize, String)], CheckError> {
        // a list may begin in the column of the key it is the value of
        let column = row.indent + usize::from(row.item);
        while self.0.last().is_some_and(|(at, _)| *at >= column) {
            self.0.pop();
        }
        if row.value.is_empty() {
            if self.0.len() == MAX_DEPTH {
                return Err(too_many("YAML mappings inside each other", MAX_DEPTH));
            }
            self.0.push((row.column, row.key.to_owned()));
        }
        let around = self.0.len() - usize::from(row.value.is_empty());
        Ok(&self.0[..around])
    }
}

/// A bed channel or an object as the header lists it.
#[derive(Debug, Default)]
pub(super) struct Listed {
    pub(super) line: u64,
    object: bool,
    /// The name of a bed channel.
    pub(super) channel: Option<String>,
    pub(super) id: Option<String>,
}

/// The `.atmos` file.
#[derive(Debug)]
pub(super) struct Header {
    /// The names of the other two files.
    pub(super) metadata: Option<String>,
    pub(super) audio: Option<String>,
    fps: Option<(u64, String)>,
    pub(super) beds: Vec<Vec<Listed>>,
    pub(super) objects: Vec<Listed>,
    /// Lines that do not read.
    pub(super) bad: Held,
}

fn bad_line(part: &'static str, line: u64, why: &str) -> Finding {
    Finding::new(Rule::Syntax, part, format!("the line has {why}")).line(line)
}

impl Header {
    /// The bytes its lists take.
    fn weight(&self) -> usize {
        let text = |text: &Option<String>| text.as_ref().map_or(0, |t| allocated(t.capacity()));
        let lists = self.beds.iter().chain([&self.objects]);
        let lists = lists.map(|list| {
            let words = list.iter().map(|l| text(&l.channel) + text(&l.id));
            list_of::<Listed>(list.capacity()) + words.sum::<usize>()
        });
        list_of::<Vec<Listed>>(self.beds.capacity()) + lists.sum::<usize>()
    }

    /// # Errors
    /// Where it is no DAMF header.
    pub(super) fn read(from: impl Read) -> Result<Self, CheckError> {
        const NO_HEADER: &str = "this is neither an ADM BWF file nor the .atmos file of a DAMF set";
        let mut text = Vec::new();
        from.take(MAX_HEADER + 1)
            .read_to_end(&mut text)
            .map_err(reading("header"))?;
        // what is no text at all is told before it is read as lines
        if text.iter().take(MAX_LINE).any(|&b| b == 0) {
            return Err(unsupported(NO_HEADER));
        }
        if text.len() as u64 > MAX_HEADER {
            return Err(too_many("bytes of the header", MAX_HEADER));
        }
        let mut header = Self {
            metadata: None,
            audio: None,
            fps: None,
            beds: Vec::new(),
            objects: Vec::new(),
            bad: Held::default(),
        };
        let mut presentations = 0;
        let mut elements = 0;
        let mut under = Under::default();
        let mut lines = Lines::new(&*text, "header");
        while let Some(line) = lines.next()? {
            let row = match line {
                Line::Row(row) => row,
                Line::Bad(line, why) => {
                    header.bad.add(|| bad_line("atmos", line, why));
                    continue;
                }
            };
            let path: Vec<_> = under.of(&row)?.iter().map(|(_, k)| k.as_str()).collect();
            let value = || Some(row.value.to_string());
            let mut twice = false;
            match (path.as_slice(), row.key) {
                (["presentations"], key) => {
                    presentations += u32::from(row.item);
                    match key {
                        "metadata" => {
                            twice = std::mem::replace(&mut header.metadata, value()).is_some();
                        }
                        "audio" => {
                            twice = std::mem::replace(&mut header.audio, value()).is_some();
                        }
                        "fps" => {
                            let fps = (row.line, row.value.to_string());
                            twice = header.fps.replace(fps).is_some();
                        }
                        _ => {}
                    }
                    // a second presentation is told below
                    twice &= presentations == 1;
                }
                (["presentations", "bedInstances"], "channels") => {
                    elements += 1;
                    header.beds.push(Vec::new());
                }
                (
                    ["presentations", "bedInstances", "channels"] | ["presentations", "objects"],
                    key,
                ) => {
                    let object = path.len() == 2;
                    let list = if object {
                        &mut header.objects
                    } else {
                        header.beds.last_mut().expect("under channels")
                    };
                    // an item begins with any of its fields
                    if row.item {
                        elements += 1;
                        list.push(Listed {
                            line: row.line,
                            object,
                            ..Listed::default()
                        });
                    }
                    if let Some(listed) = list.last_mut() {
                        twice = match key {
                            "channel" => std::mem::replace(&mut listed.channel, value()).is_some(),
                            "ID" => std::mem::replace(&mut listed.id, value()).is_some(),
                            _ => false,
                        };
                    }
                }
                _ => {}
            }
            if elements > MAX_ELEMENTS {
                return Err(too_many("elements of the header", MAX_ELEMENTS));
            }
            if twice {
                let why = format!("a second {}", row.key);
                header.bad.add(|| bad_line("atmos", row.line, &why));
            }
        }
        if presentations == 0 {
            return Err(unsupported(NO_HEADER));
        }
        if presentations > 1 {
            return Err(unsupported(format!(
                "the header has {presentations} presentations; one is read"
            )));
        }
        Ok(header)
    }
}

/// A value of an event: numbers are compared as numbers, however written.
#[derive(Debug, Clone, PartialEq)]
pub(super) enum Value {
    Number(f64),
    List(Vec<f64>),
    Word(String),
}

fn number(text: &str) -> Option<f64> {
    // `inf` and `nan` are words here
    text.parse().ok().filter(|n: &f64| n.is_finite())
}

impl Value {
    fn of(text: &str) -> Self {
        if let Some(n) = number(text) {
            return Self::Number(n);
        }
        let list = text.strip_prefix('[').and_then(|t| t.strip_suffix(']'));
        match list.and_then(|t| t.split(',').map(|n| number(n.trim())).collect()) {
            Some(list) => Self::List(list),
            None => Self::Word(match text {
                // YAML writes the number so, and the Dolby tools the word
                "-.inf" | "-.Inf" | "-.INF" => "-inf".into(),
                "True" | "TRUE" => "true".into(),
                "False" | "FALSE" => "false".into(),
                _ => text.into(),
            }),
        }
    }

    /// Whether a field named `key` takes it. A field that is not known takes
    /// anything.
    pub(super) fn fits(&self, key: &str) -> bool {
        match (key, self) {
            ("active" | "snap" | "elevation" | "trimBypass", v) => {
                matches!(v, Self::Word(w) if w == "true" || w == "false")
            }
            ("pos", v) => matches!(v, Self::List(p) if p.len() == 3),
            ("gain", Self::Word(w)) => w == "-inf",
            ("rampLength", v) => matches!(v, Self::Number(n) if *n >= 0.0 && n.fract() == 0.0),
            ("gain" | "size" | "importance" | "screenFactor" | "depthFactor", v) => {
                matches!(v, Self::Number(_))
            }
            _ => true,
        }
    }
}

impl std::fmt::Display for Value {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Number(n) => write!(f, "{n}"),
            Self::List(list) => {
                f.write_str("[")?;
                for (i, n) in list.iter().take(4).enumerate() {
                    write!(f, "{}{n}", if i > 0 { ", " } else { "" })?;
                }
                f.write_str(if list.len() > 4 { ", ...]" } else { "]" })
            }
            Self::Word(word) => f.write_str(&quoted(word)),
        }
    }
}

pub(super) type Fields = Vec<(Cow<'static, str>, Value)>;

/// One event as the file has it.
#[derive(Debug, Default)]
pub(super) struct Event {
    pub(super) line: u64,
    pub(super) id: Option<String>,
    /// The ID is its own, and not that of the event before it.
    named: bool,
    pub(super) sample: Option<String>,
    pub(super) fields: Fields,
    /// A field given twice in the event itself, and its other value.
    pub(super) twice: Option<(Cow<'static, str>, Value, Value)>,
}

/// The fields given to an element at one sample.
#[derive(Debug, Default)]
struct Given {
    fields: Fields,
    /// The most bytes they took so far, at this sample or one before it: that
    /// is what the budget has of them.
    counted: usize,
}

impl Given {
    /// [`put`], with what is held counted in `budget`.
    fn hold(
        &mut self,
        new: Fields,
        budget: &mut Budget,
    ) -> Result<Option<(Cow<'static, str>, Value, Value)>, CheckError> {
        let differs = put(&mut self.fields, new);
        let more = weight(&self.fields).saturating_sub(self.counted);
        budget.take(more)?;
        self.counted += more;
        if self.fields.len() > MAX_SAMPLE_FIELDS {
            return Err(too_many(
                "fields of an element at one sample",
                MAX_SAMPLE_FIELDS,
            ));
        }
        Ok(differs)
    }
}

/// The bytes `fields` take.
fn weight(fields: &Fields) -> usize {
    let field = |(key, value): &(Cow<str>, Value)| {
        let key = match key {
            Cow::Owned(key) => allocated(key.capacity()),
            Cow::Borrowed(_) => 0,
        };
        key + match value {
            Value::Number(_) => 0,
            Value::List(list) => list_of::<f64>(list.capacity()),
            Value::Word(word) => allocated(word.capacity()),
        }
    };
    let list = list_of::<(Cow<str>, Value)>(fields.capacity());
    list + fields.iter().map(field).sum::<usize>()
}

/// The names of the fields the tools write, which are most of a file.
const FIELDS: [&str; 16] = [
    "active",
    "pos",
    "snap",
    "elevation",
    "zones",
    "size",
    "decorr",
    "importance",
    "gain",
    "rampLength",
    "trimBypass",
    "dialog",
    "music",
    "screenFactor",
    "depthFactor",
    "headTrackMode",
];

fn field_name(key: &str) -> Cow<'static, str> {
    match FIELDS.iter().find(|name| **name == key) {
        Some(name) => Cow::Borrowed(name),
        None => Cow::Owned(key.to_owned()),
    }
}

/// Puts `new` into `held`; the first field of it that `held` has with another
/// value is returned, with that value and the new one.
fn put(held: &mut Fields, new: Fields) -> Option<(Cow<'static, str>, Value, Value)> {
    let mut differs = None;
    for (key, value) in new {
        match held.iter_mut().find(|(k, _)| *k == key) {
            Some((_, old)) if *old != value => {
                let old = std::mem::replace(old, value.clone());
                differs.get_or_insert((key, old, value));
            }
            Some(_) => {}
            None => held.push((key, value)),
        }
    }
    differs
}

/// Reads the metadata file: its rate, then each event to `take`. Lines that
/// do not read go to `bad`.
pub(super) fn events(
    from: impl Read,
    mut bad: impl FnMut(Finding),
    mut take: impl FnMut(Event) -> Result<(), CheckError>,
) -> Result<Option<(u64, String)>, CheckError> {
    let mut lines = Lines::new(BufReader::with_capacity(1 << 16, from), "metadata");
    let mut under = Under::default();
    let mut rate = None;
    let mut event: Option<Event> = None;
    while let Some(line) = lines.next()? {
        let row = match line {
            Line::Row(row) => row,
            Line::Bad(line, why) => {
                bad(bad_line("metadata", line, why));
                continue;
            }
        };
        match under.of(&row)? {
            [] if row.key == "sampleRate" => {
                if rate.replace((row.line, row.value.to_string())).is_some() {
                    bad(bad_line("metadata", row.line, "a second sampleRate"));
                }
            }
            [(_, list)] if list == "events" => {
                if row.item {
                    // the Conversion Tool names an element once for the events
                    // of it that follow each other
                    let id = match event.take() {
                        Some(event) => {
                            let id = event.id.clone();
                            take(event)?;
                            id
                        }
                        None => None,
                    };
                    event = Some(Event {
                        line: row.line,
                        id,
                        ..Event::default()
                    });
                }
                let Some(event) = &mut event else {
                    bad(bad_line("metadata", row.line, "a field of no event"));
                    continue;
                };
                match row.key {
                    key @ ("ID" | "samplePos") => {
                        let (held, given) = if key == "ID" {
                            let given = std::mem::replace(&mut event.named, true);
                            (&mut event.id, given)
                        } else {
                            let given = event.sample.is_some();
                            (&mut event.sample, given)
                        };
                        let old = held.replace(row.value.to_string());
                        // one whole number can be written in two ways
                        let whole = |text: &str| text.parse::<u64>().ok();
                        let same = |old: &str| {
                            old == row.value
                                || whole(old).is_some_and(|n| whole(&row.value) == Some(n))
                        };
                        if let Some(old) = old.filter(|old| given && !same(old)) {
                            let said = [&*old, &*row.value];
                            let [mut old, mut new] = said.map(Value::of);
                            if old == new {
                                // `10` and `10.0`, which is no ID
                                [old, new] = said.map(|text| Value::Word(text.to_owned()));
                            }
                            event.twice = event
                                .twice
                                .take()
                                .or_else(|| Some((Cow::Owned(key.to_owned()), old, new)));
                        }
                    }
                    key => {
                        if event.fields.len() == MAX_FIELDS {
                            return Err(too_many("fields of an event", MAX_FIELDS));
                        }
                        if key.len().max(row.value.len()) > MAX_VALUE {
                            return Err(too_many("bytes of a value of an event", MAX_VALUE));
                        }
                        let field = (field_name(key), Value::of(&row.value));
                        let twice = put(&mut event.fields, vec![field]);
                        event.twice = event.twice.take().or(twice);
                    }
                }
            }
            _ => {}
        }
    }
    if let Some(event) = event {
        take(event)?;
    }
    Ok(rate)
}

/// An element of the header, and what its events were found to say.
#[derive(Debug, Default)]
struct Element {
    line: u64,
    object: bool,
    /// The latest sample an event had so far, and the fields given there.
    latest: Option<u64>,
    given: Given,
    /// Its audio column.
    column: usize,
    /// The earliest sample of an event, and of one with a position.
    first: Option<u64>,
    placed: Option<u64>,
    /// The events of an object that change `active`, in the order of the file.
    switches: Vec<Switch>,
    /// The latest sample of an event with `active`.
    switched: Option<u64>,
    /// One of them stands after a later one: which of them change anything is
    /// known with all of them, and those are kept as the file is read again.
    shuffled: bool,
}

/// An event that says whether an object is active.
#[derive(Debug, Clone, Copy)]
struct Switch {
    sample: u64,
    line: u64,
    inactive: bool,
}

fn earlier(held: &mut Option<u64>, sample: u64) {
    *held = Some(held.map_or(sample, |s| s.min(sample)));
}

/// Checks a DAMF set given as its three files; `audio` is `None` for a set
/// that has none.
///
/// # Errors
/// As [`super::check`].
pub fn check_damf(
    header: impl Read,
    metadata: impl Read + Seek,
    audio: Option<impl Read + Seek>,
) -> Result<Report, CheckError> {
    let budget = &mut Budget::new(MAX_HELD);
    check_set(Header::read(header)?, metadata, audio, budget)
}

pub(super) fn check_set(
    header: Header,
    mut metadata: impl Read + Seek,
    mut audio: Option<impl Read + Seek>,
    budget: &mut Budget,
) -> Result<Report, CheckError> {
    let mut report = Report::new(Format::Damf);
    let mut samples = None;
    match &mut audio {
        Some(file) => samples = audio::read_caf(file, &mut report)?,
        None => report.add(Finding::new(
            Rule::AudioAbsent,
            "audio",
            format!(
                "there is no {}: the columns and the end of the audio were not checked, and the Dolby tools do not open the set",
                quoted(header.audio.as_deref().unwrap_or_default())
            ),
        )),
    }
    let mut elements = check_header(header, &mut report, budget)?;
    if audio::length(&mut metadata).map_err(reading("metadata"))? > MAX_METADATA {
        return Err(too_many("bytes of the metadata", MAX_METADATA));
    }
    let mut late = Late::default();
    // the events past the end of the audio, which are that only where metadata
    // and audio have one rate: it is known once the metadata has been read
    let mut beyond = Held::default();
    let rate = {
        let report = RefCell::new(&mut report);
        events(
            &mut metadata,
            |finding| report.borrow_mut().add(finding),
            |event| {
                let report = &mut **report.borrow_mut();
                take_event(event, &mut elements, report, &mut late, &mut beyond, budget)
            },
        )?
    };
    check_rate(rate, &mut report, beyond);
    if !late.keys.is_empty() {
        metadata.rewind().map_err(reading("metadata"))?;
        for element in elements.values_mut().filter(|e| e.shuffled) {
            budget.free(std::mem::take(&mut element.switches));
        }
        events(
            &mut metadata,
            |_| {},
            |event| late.take(event, &mut elements, &mut report, budget),
        )?;
        late.release(budget);
    }
    // these count up to here though no event is held to them as the file is
    // read again: in order all of the fields can be among them
    for element in elements.values_mut() {
        budget.give(std::mem::take(&mut element.given).counted);
    }
    for (id, element) in elements.iter().filter(|(_, e)| e.object) {
        let at = |rule, message: &str| {
            Finding::new(rule, "atmos", message)
                .line(element.line)
                .element(id)
        };
        let Some(first) = element.first else {
            report.add(at(
                Rule::NoPosition,
                "the object has no event, so nothing says where it is",
            ));
            continue;
        };
        if element.placed.is_none_or(|placed| placed > first) {
            report.add(
                at(
                    Rule::NoPosition,
                    "the first event of the object gives no position",
                )
                .sample(first),
            );
        }
        if first > 0 {
            report.add(
                at(
                    Rule::LateStart,
                    "the first event of the object is after the start: nothing says where it is before",
                )
                .sample(first),
            );
        }
    }
    // which column is whose is known where there are as many as elements
    let aligned = ![Rule::ColumnMissing, Rule::ColumnExtra]
        .iter()
        .any(|rule| report.counts.contains_key(rule));
    if let (Some(mut file), Some(samples), true) = (audio, samples, aligned) {
        check_inactive(&mut file, &samples, elements, &mut report, budget)?;
    }
    Ok(report)
}

/// Warns of sound in the column of an object while its events say
/// `active: false`, which the encoders ignore. The samples of those stretches
/// alone are read, all objects in one pass.
fn check_inactive(
    file: &mut (impl Read + Seek),
    samples: &audio::Samples,
    elements: BTreeMap<u32, Element>,
    report: &mut Report,
    budget: &mut Budget,
) -> Result<(), CheckError> {
    let mut stretches = Vec::new();
    for (id, mut element) in elements {
        budget.give(entry::<u32, Element>());
        // the last event of a sample is the one that counts
        element
            .switches
            .sort_unstable_by_key(|s| (s.sample, s.line));
        let mut from: Option<Switch> = None;
        for (k, switch) in element.switches.iter().enumerate() {
            let next = element.switches.get(k + 1);
            if next.is_some_and(|next| next.sample == switch.sample) {
                continue;
            }
            match from {
                Some(start) if !switch.inactive => {
                    let stretch = (id, element.column, start, switch.sample);
                    budget.push(&mut stretches, stretch)?;
                    from = None;
                }
                None if switch.inactive => from = Some(*switch),
                _ => {}
            }
        }
        if let Some(start) = from {
            let stretch = (id, element.column, start, samples.frames);
            budget.push(&mut stretches, stretch)?;
        }
        budget.free(element.switches);
    }
    stretches.retain(|(_, _, start, end)| start.sample < (*end).min(samples.frames));
    stretches.sort_unstable_by_key(|(id, _, start, _)| (start.sample, *id));
    // the columns, and the peaks of them
    budget.take(list_of::<(usize, Range<u64>)>(stretches.len()))?;
    budget.take(list_of::<u32>(stretches.len()))?;
    let columns: Vec<_> = stretches
        .iter()
        .map(|(_, column, start, end)| (*column, start.sample..(*end).min(samples.frames)))
        .collect();
    let peaks = samples
        .peaks(file, &columns)
        .map_err(reading("audio file"))?;
    for ((id, _, start, _), (peak, (_, stretch))) in
        stretches.iter().zip(peaks.iter().zip(&columns))
    {
        if *peak > 0 {
            report.add(
                Finding::new(
                    Rule::InactiveSound,
                    "metadata",
                    format!(
                        "active is false up to sample {}, and the audio of the object has a peak of {:.1} dBFS there: an encoder can ignore active and encode it",
                        stretch.end,
                        20.0 * (f64::from(*peak) / f64::from(1 << 23)).log10()
                    ),
                )
                .line(start.line)
                .element(id)
                .sample(start.sample),
            );
        }
    }
    Ok(())
}

/// The findings of the header, and its elements by id.
fn check_header(
    header: Header,
    report: &mut Report,
    budget: &mut Budget,
) -> Result<BTreeMap<u32, Element>, CheckError> {
    let own = header.weight();
    budget.take(own)?;
    report.add_held(Rule::Syntax, header.bad);
    match &header.fps {
        Some((line, fps)) => {
            report.fps = Some(fps.clone());
            if !DAMF_FRAME_RATES.contains(&fps.as_str()) {
                report.add(
                    Finding::new(
                        Rule::Fps,
                        "atmos",
                        format!(
                            "fps is {}, and the Dolby tools list {}",
                            quoted(fps),
                            DAMF_FRAME_RATES.join(", ")
                        ),
                    )
                    .line(*line),
                );
            }
        }
        None => report.add(Finding::new(Rule::Fps, "atmos", "the header has no fps")),
    }
    let mut elements = BTreeMap::new();
    let mut names = Vec::new();
    let mut columns = 0u32;
    report.objects = header.objects.len();
    let mut seen = BTreeSet::new();
    for bed in &header.beds {
        let mut highest = None;
        for listed in bed {
            let name = listed.channel.as_deref().unwrap_or_default();
            let rank = DAMF_BED_ORDER
                .iter()
                .position(|ch| damf_channel_name(*ch) == name);
            match rank {
                None => report.add(
                    Finding::new(
                        Rule::Value,
                        "atmos",
                        format!("{} is no bed channel of a DAMF set", quoted(name)),
                    )
                    .line(listed.line),
                ),
                Some(_) if rank < highest => report.add(
                    Finding::new(
                        Rule::BedOrder,
                        "atmos",
                        format!(
                            "bed channel {name} stands after {}; the encoder takes a bed in the order {}",
                            damf_channel_name(DAMF_BED_ORDER[highest.unwrap_or_default()]),
                            DAMF_BED_ORDER.map(damf_channel_name).join(" ")
                        ),
                    )
                    .line(listed.line),
                ),
                // a bed can be in several parts, and has a channel once in all
                Some(rank) if seen.contains(&rank) => report.add(
                    Finding::new(
                        Rule::BedOrder,
                        "atmos",
                        format!("bed channel {name} is there a second time; the encoder takes it once"),
                    )
                    .line(listed.line),
                ),
                Some(_) => highest = rank,
            }
            seen.extend(rank);
            names.push(rank.map(|r| DAMF_BED_ORDER[r]));
            budget.take(allocated(name.len()))?;
            budget.push(&mut report.bed, name.to_owned())?;
        }
    }
    for listed in header.beds.iter().flatten().chain(&header.objects) {
        columns += 1;
        let id = listed.id.as_deref().unwrap_or_default();
        let Ok(id) = id.parse::<u32>() else {
            report.add(
                Finding::new(
                    Rule::Value,
                    "atmos",
                    format!("the element has the ID {}, which is no number", quoted(id)),
                )
                .line(listed.line),
            );
            continue;
        };
        let element = Element {
            line: listed.line,
            object: listed.object,
            column: columns as usize - 1,
            ..Element::default()
        };
        budget.take(entry::<u32, Element>())?;
        if let Some(before) = elements.insert(id, element) {
            budget.give(entry::<u32, Element>());
            report.add(
                Finding::new(
                    Rule::DuplicateId,
                    "atmos",
                    format!("the element of line {} has the same ID", before.line),
                )
                .line(listed.line)
                .element(id),
            );
        }
    }
    check_bed(&names, report, "atmos");
    if let Some(channels) = report.channels
        && channels != columns
    {
        let (rule, say) = if channels < columns {
            (Rule::ColumnMissing, "less than")
        } else {
            (Rule::ColumnExtra, "more than")
        };
        report.add(Finding::new(
            rule,
            "audio",
            format!(
                "the audio has {channels} columns, {say} the {columns} of the header ({} bed channels and {} objects)",
                report.bed.len(),
                report.objects
            ),
        ));
    }
    budget.give(own);
    Ok(elements)
}

/// Warns of a bed that is not that of 7.1.2. `None` is a channel of a name
/// that is not known.
pub(super) fn check_bed(channels: &[Option<BedChannel>], report: &mut Report, part: &'static str) {
    let held: BTreeSet<_> = channels
        .iter()
        .map(|ch| ch.map(damf_channel_name))
        .collect();
    let whole: BTreeSet<_> = STANDARD_BED
        .iter()
        .map(|ch| Some(damf_channel_name(*ch)))
        .collect();
    if held != whole {
        let bed = if report.bed.is_empty() {
            "there is no bed".to_owned()
        } else {
            format!("the bed is {}", quoted(&report.bed.join(" ")))
        };
        report.add(Finding::new(
            Rule::BedNot712,
            part,
            format!(
                "{bed}, not the ten channels of 7.1.2: an encoder can leave channels of such a bed silent"
            ),
        ));
    }
}

/// A `sampleRate`, which is a whole number however it is written.
pub(super) fn rate_of(text: &str) -> Option<u32> {
    number(text)
        .filter(|r| r.fract() == 0.0 && *r >= 1.0 && *r <= f64::from(u32::MAX))
        .map(|r| r as u32)
}

/// Holds the rate of the metadata to that of the audio, and adds the events
/// past the end, which are so only on one clock.
fn check_rate(rate: Option<(u64, String)>, report: &mut Report, beyond: Held) {
    let said = rate.as_ref().and_then(|(_, r)| rate_of(r));
    let (Some((line, text)), Some(said)) = (&rate, said) else {
        let finding = Finding::new(
            Rule::Value,
            "metadata",
            match &rate {
                Some((_, text)) => format!("sampleRate is {}, which is no rate", quoted(text)),
                None => "it has no sampleRate".into(),
            },
        );
        report.add(match rate {
            Some((line, _)) => finding.line(line),
            None => finding,
        });
        return;
    };
    match report.sample_rate {
        Some(audio) if audio != said => report.add(
            Finding::new(
                Rule::RateMismatch,
                "metadata",
                format!(
                    "sampleRate is {}, and the audio is at {audio} Hz",
                    quoted(text)
                ),
            )
            .line(*line),
        ),
        Some(_) => report.add_held(Rule::BeyondEnd, beyond),
        None => report.sample_rate = Some(said),
    }
}

/// The finding of an event that gives a field another value than one before
/// it at the same sample.
fn conflict(
    line: u64,
    id: u32,
    sample: u64,
    (key, old, new): (Cow<'static, str>, Value, Value),
) -> Finding {
    Finding::new(
        Rule::Conflict,
        "metadata",
        format!(
            "{} is both {old} and {new} at one sample",
            // a word, by the reader of the lines
            if key.len() > 40 { "a field" } else { &key }
        ),
    )
    .line(line)
    .element(id)
    .sample(sample)
}

/// The events that stand after a later one of their element. Whether they
/// contradict one before them takes the file a second time.
#[derive(Debug, Default)]
struct Late {
    /// The element and the sample of each, and the fields given there.
    keys: BTreeMap<(u32, u64), Given>,
    /// The latest sample so far of each of these elements, as the file is read
    /// again.
    latest: BTreeMap<u32, u64>,
}

impl Late {
    /// Keeps `sample` of `id`, at which an event stands after a later one.
    fn keep(&mut self, id: u32, sample: u64, budget: &mut Budget) -> Result<(), CheckError> {
        if let btree_map::Entry::Vacant(key) = self.keys.entry((id, sample)) {
            budget.take(entry::<(u32, u64), Given>())?;
            key.insert(Given::default());
        }
        if let btree_map::Entry::Vacant(key) = self.latest.entry(id) {
            budget.take(entry::<u32, u64>())?;
            key.insert(0);
        }
        Ok(())
    }

    /// Gives back what is held here.
    fn release(self, budget: &mut Budget) {
        let fields = self.keys.values().map(|given| given.counted);
        budget.give(
            fields.sum::<usize>()
                + self.keys.len() * entry::<(u32, u64), Given>()
                + self.latest.len() * entry::<u32, u64>(),
        );
    }

    fn take(
        &mut self,
        event: Event,
        elements: &mut BTreeMap<u32, Element>,
        report: &mut Report,
        budget: &mut Budget,
    ) -> Result<(), CheckError> {
        let (Some(id), Some(sample)) = (
            event.id.as_deref().and_then(|id| id.parse().ok()),
            event.sample.as_deref().and_then(|s| s.parse::<u64>().ok()),
        ) else {
            return Ok(());
        };
        // of the others there is nothing to keep, and no end to their ids
        let Some(latest) = self.latest.get_mut(&id) else {
            return Ok(());
        };
        let late = sample < *latest;
        *latest = sample.max(*latest);
        if let Some(element) = elements.get_mut(&id).filter(|e| e.shuffled)
            && let Some(switch) = event.switch(sample)
        {
            budget.push(&mut element.switches, switch)?;
        }
        let Some(held) = self.keys.get_mut(&(id, sample)) else {
            return Ok(());
        };
        let differs = held.hold(event.fields, budget)?;
        // one that is not late was held to the others as it was read
        if late && let Some(differs) = differs {
            report.add(conflict(event.line, id, sample, differs));
        }
        Ok(())
    }
}

impl Event {
    /// What it says of `active`, if anything.
    fn switch(&self, sample: u64) -> Option<Switch> {
        let (_, value) = self.fields.iter().find(|(k, _)| k == "active")?;
        Some(Switch {
            sample,
            line: self.line,
            inactive: *value == Value::Word("false".into()),
        })
    }
}

/// Takes one event of the metadata, in the order of the file.
fn take_event(
    event: Event,
    elements: &mut BTreeMap<u32, Element>,
    report: &mut Report,
    late: &mut Late,
    beyond: &mut Held,
    budget: &mut Budget,
) -> Result<(), CheckError> {
    report.events += 1;
    let line = event.line;
    let bad = |field: &str, value: &str| {
        Finding::new(
            Rule::Value,
            "metadata",
            format!("{field} is {value}, which it does not take"),
        )
        .line(line)
    };
    let missing = |field: &str| {
        Finding::new(Rule::Value, "metadata", format!("the event has no {field}")).line(line)
    };
    let id = event.id.as_deref();
    let Some(id) = id.and_then(|id| id.parse::<u32>().ok()) else {
        report.add(id.map_or_else(|| missing("ID"), |id| bad("ID", &quoted(id))));
        return Ok(());
    };
    let Some(element) = elements.get_mut(&id) else {
        report.add(
            Finding::new(
                Rule::UnknownId,
                "metadata",
                "the header has no element of this ID",
            )
            .line(line)
            .element(id),
        );
        return Ok(());
    };
    let sample = event.sample.as_deref();
    let Some(sample) = sample.and_then(|s| s.parse::<u64>().ok()) else {
        report.add(
            sample
                .map_or_else(|| missing("samplePos"), |s| bad("samplePos", &quoted(s)))
                .element(id),
        );
        return Ok(());
    };
    for (key, value) in event.fields.iter().filter(|(k, v)| !v.fits(k)) {
        report.add(bad(key, &value.to_string()).element(id).sample(sample));
    }
    if let Some(end) = report.frames
        && sample >= end
    {
        beyond.add(|| {
            Finding::new(
                Rule::BeyondEnd,
                "metadata",
                format!("the audio ends at sample {end}: the event never happens"),
            )
            .line(line)
            .element(id)
            .sample(sample)
        });
    }
    if let Some(switch) = event.switch(sample).filter(|_| element.object) {
        if element.switched.is_some_and(|latest| sample < latest) {
            element.shuffled = true;
        } else {
            element.switched = Some(sample);
        }
        // told again: in order it changes nothing
        let before = element.switches.last().is_some_and(|s| s.inactive);
        if !element.shuffled && switch.inactive != before {
            budget.push(&mut element.switches, switch)?;
        }
    }
    if event.fields.iter().any(|(k, _)| k == "pos") {
        earlier(&mut element.placed, sample);
    }
    earlier(&mut element.first, sample);
    if let Some(twice) = event.twice {
        report.add(conflict(line, id, sample, twice));
    }
    match element.latest {
        Some(latest) if sample < latest => {
            report.add(
                Finding::new(
                    Rule::EventOrder,
                    "metadata",
                    format!("the event stands after one of sample {latest}"),
                )
                .line(line)
                .element(id)
                .sample(sample),
            );
            late.keep(id, sample, budget)?;
        }
        latest => {
            if latest != Some(sample) {
                element.latest = Some(sample);
                element.given.fields.clear();
            }
            if let Some(differs) = element.given.hold(event.fields, budget)? {
                report.add(conflict(line, id, sample, differs));
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{Budget, Event, Given, Late, Report};
    use crate::inspect::Format;
    use std::collections::BTreeMap;

    /// The second reading of a file keeps nothing of the ids it is not for,
    /// of which a file can have as many as it has events.
    #[test]
    fn an_id_without_a_late_event_is_not_kept() {
        let mut late = Late::default();
        late.keys.insert((10, 5), Given::default());
        late.latest.insert(10, 0);
        let mut report = Report::new(Format::Damf);
        let budget = &mut Budget::new(1 << 10);
        for id in 0..1000 {
            let event = Event {
                id: Some(id.to_string()),
                sample: Some("5".into()),
                ..Event::default()
            };
            late.take(event, &mut BTreeMap::new(), &mut report, budget)
                .unwrap();
        }
        assert_eq!((late.latest.len(), late.keys.len()), (1, 1));
    }
}

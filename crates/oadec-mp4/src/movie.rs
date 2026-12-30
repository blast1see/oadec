//! `moov` (ISO/IEC 14496-12, 8.2.1): the tracks, and what is needed to read
//! one. It is walked in the input, level by level; only the boxes that are
//! used are read into memory, one at a time.

use std::io::Read;

use crate::boxes::{Fields, Kind, child, long, uint};
use crate::error::{Error, Fault};
use crate::fragments::Defaults;
use crate::input::{Header, Inner, Input};
use crate::limits;
use crate::tables::{Sizes, Table, Tables};
use crate::tracks::{Codec, Edit, Edits, Track, TrackKind, Unsupported};

/// What a `moov` says.
#[derive(Debug, Default)]
pub(crate) struct Movie {
    pub tracks: Vec<Track>,
    /// The tables of each of them that can be read.
    pub tables: Vec<Option<Tables>>,
    /// It has an `mvex`: fragments may follow.
    pub fragmented: bool,
    pub defaults: Vec<Defaults>,
}

/// The input, and what may still be read of it into memory.
struct Reader<'a, R> {
    input: &'a mut Input<R>,
    /// Of [`limits::METADATA`].
    metadata: u64,
    /// Of [`limits::TABLES`].
    tables: u64,
}

impl<R: Read> Reader<'_, R> {
    /// The next box inside `parent`, once `before` is passed over.
    fn next(&mut self, parent: &Inner) -> Result<Option<Inner>, Error> {
        self.input.inner(parent.end)
    }

    fn pass(&mut self, of: &Inner) -> Result<(), Error> {
        self.input.skip_to(of.end)
    }

    /// The first `most` bytes of the data of `of` in memory, which grows as
    /// they arrive.
    fn load(&mut self, of: &Inner, most: u64) -> Result<Vec<u8>, Error> {
        let size = (of.end - self.input.offset()).min(most);
        self.metadata = self
            .metadata
            .checked_sub(size)
            .ok_or(Error::damaged(of.at, Fault::MetadataTooLarge))?;
        let mut data = Vec::new();
        self.input.collect(size, &mut data)?;
        Ok(data)
    }

    fn whole(&mut self, of: &Inner) -> Result<Vec<u8>, Error> {
        self.load(of, u64::MAX)
    }
}

/// The most that is read of `mvhd`, `tkhd` and `mdhd`: no field that is used
/// is behind it.
const HEAD: u64 = 40;

/// Keeps `value` where there is none yet; otherwise the box is there twice.
fn keep<T>(slot: &mut Option<T>, value: T, again: &mut bool) {
    *again |= slot.is_some();
    slot.get_or_insert(value);
}

/// Reads the `moov` of `header`, before which `input` stands.
pub(crate) fn movie<R: Read>(input: &mut Input<R>, header: &Header) -> Result<Movie, Error> {
    let end = header.end.ok_or(Error::damaged(header.at, Fault::Size))?;
    input.enter(header);
    let moov = Inner {
        kind: header.kind,
        at: header.at,
        end,
    };
    let mut reader = Reader {
        input,
        metadata: limits::METADATA,
        tables: limits::TABLES,
    };
    let mut movie = Movie::default();
    let mut timescale = None;
    let mut again = false;
    while let Some(of) = reader.next(&moov)? {
        match &of.kind {
            b"mvhd" => {
                let ticks = clock(&reader.load(&of, HEAD)?, &of)?.0;
                if ticks == 0 {
                    return Err(Error::damaged(of.at, Fault::Timescale));
                }
                keep(&mut timescale, ticks, &mut again);
            }
            b"trak" => {
                if movie.tracks.len() == limits::TRACKS {
                    return Err(Error::damaged(of.at, Fault::TooManyTracks));
                }
                let (track, tables) = track(&mut reader, &of)?;
                if movie.tracks.iter().any(|t| t.id == track.id) {
                    return Err(Error::damaged(of.at, Fault::TrackIdTwice));
                }
                movie.tracks.push(track);
                movie.tables.push(tables);
            }
            b"mvex" => {
                again |= std::mem::replace(&mut movie.fragmented, true);
                extends(&mut reader, &of, &mut movie.defaults)?;
            }
            b"cmov" => return Err(Error::damaged(of.at, Fault::CompressedMovie)),
            b"rmra" => return Err(Error::damaged(of.at, Fault::ReferenceMovie)),
            _ => {}
        }
        if again {
            return Err(Error::damaged(of.at, Fault::Repeated));
        }
        reader.pass(&of)?;
    }
    for track in &mut movie.tracks {
        if let Some(edits) = &mut track.edits {
            edits.timescale = timescale;
        }
    }
    Ok(movie)
}

/// `mvhd` and `mdhd` (8.2.2 and 8.4.2): the timescale, and what follows the
/// duration.
fn clock<'a>(data: &'a [u8], of: &Inner) -> Result<(u32, Fields<'a>), Error> {
    let mut fields = Fields { data, at: of.at };
    let long = long(fields.full()?.0, of.at)?;
    fields.time(long)?;
    fields.time(long)?;
    let timescale = fields.u32()?;
    fields.time(long)?;
    Ok((timescale, fields))
}

/// `mvex` (8.8.1): the `trex` of each track.
fn extends<R: Read>(
    reader: &mut Reader<'_, R>,
    mvex: &Inner,
    all: &mut Vec<Defaults>,
) -> Result<(), Error> {
    while let Some(of) = reader.next(mvex)? {
        if &of.kind == b"trex" {
            let bytes: [u8; 24] = reader.input.fields(&of)?;
            let word = |i: usize| uint(&bytes[4 * i..4 * i + 4]) as u32;
            let defaults = Defaults {
                track: word(1),
                entry: word(2),
                duration: word(3),
                size: word(4),
            };
            if all.iter().any(|of| of.track == defaults.track) {
                return Err(Error::damaged(of.at, Fault::Repeated));
            }
            if all.len() == limits::TRACKS {
                return Err(Error::damaged(of.at, Fault::TooManyTracks));
            }
            all.push(defaults);
        }
        reader.pass(&of)?;
    }
    Ok(())
}

/// What has been found of a `trak`.
#[derive(Default)]
struct Draft {
    /// A box is there twice that may be there once.
    again: bool,
    /// The id, and whether the track is enabled.
    head: Option<(u32, bool)>,
    media: Option<()>,
    kind: Option<TrackKind>,
    name: Option<String>,
    /// The timescale, and the language.
    clock: Option<(u32, String)>,
    /// What `elng` says, which may be nothing.
    language: Option<Option<String>>,
    lists: Option<()>,
    edits: Option<Edits>,
    information: Option<()>,
    places: Option<()>,
    /// Whether each data reference is to this file; or there are too many.
    references: Option<Option<Vec<bool>>>,
    samples: Option<()>,
    entries: Option<Entries>,
    sizes: Option<Sizes>,
    offsets: Option<Table>,
    chunks: Option<Table>,
    times: Option<Table>,
    /// What is wrong with a table that came before the kind of the track.
    fault: Option<Error>,
}

/// What an `stsd` says.
#[derive(Default)]
struct Entries {
    count: u32,
    first: Option<Kind>,
    /// Why they cannot be read, when that is told by them alone.
    refused: Option<Unsupported>,
    /// The data references they use, counted from 1.
    references: Vec<u16>,
}

impl Draft {
    /// Whether the track may be one that is read, as far as is known.
    fn may_be_read(&self) -> bool {
        self.kind.is_none_or(|kind| kind == TrackKind::Audio)
    }
}

/// `trak` (8.3.1).
fn track<R: Read>(
    reader: &mut Reader<'_, R>,
    trak: &Inner,
) -> Result<(Track, Option<Tables>), Error> {
    let room = reader.tables;
    let mut draft = Draft::default();
    while let Some(of) = reader.next(trak)? {
        match &of.kind {
            b"tkhd" => {
                let data = reader.load(&of, HEAD)?;
                let mut fields = Fields {
                    data: &data,
                    at: of.at,
                };
                let (version, flags) = fields.full()?;
                let long = long(version, of.at)?;
                fields.time(long)?;
                fields.time(long)?;
                let head = (fields.u32()?, flags & 1 != 0);
                keep(&mut draft.head, head, &mut draft.again);
            }
            b"edts" => {
                keep(&mut draft.lists, (), &mut draft.again);
                while let Some(of) = reader.next(&of)? {
                    if &of.kind == b"elst" {
                        let edits = edits(reader, &of)?;
                        keep(&mut draft.edits, edits, &mut draft.again);
                    }
                    reader.pass(&of)?;
                }
            }
            b"mdia" => {
                keep(&mut draft.media, (), &mut draft.again);
                media(reader, &of, &mut draft)?;
            }
            _ => {}
        }
        reader.pass(&of)?;
    }
    let (track, tables) = finish(draft, trak)?;
    let held = tables.as_ref().map_or(0, Tables::held);
    reader.tables = room - held;
    Ok((track, tables))
}

/// `elst` (8.6.6).
fn edits<R: Read>(reader: &mut Reader<'_, R>, of: &Inner) -> Result<Edits, Error> {
    let head: [u8; 8] = reader.input.fields(of)?;
    let long = long(head[0], of.at)?;
    let count = uint(&head[4..]) as u32;
    let size = if long { 20 } else { 12 };
    if u64::from(count) * size != of.end - reader.input.offset() {
        return Err(Error::damaged(of.at, Fault::Count));
    }
    let data = reader.load(of, limits::EDITS as u64 * size)?;
    let entries = data.chunks_exact(size as usize).map(|entry| {
        let (duration, rest) = entry.split_at(if long { 8 } else { 4 });
        let (time, rate) = rest.split_at(duration.len());
        let time = uint(time).cast_signed();
        // the sign of the shorter one is in its own first bit
        let time = if long { time } else { i64::from(time as i32) };
        Edit {
            duration: uint(duration),
            media_time: (time != -1).then_some(time),
            rate: uint(rate) as u32,
        }
    });
    Ok(Edits {
        count,
        entries: entries.collect(),
        timescale: None,
    })
}

/// `mdia` (8.4.1).
fn media<R: Read>(
    reader: &mut Reader<'_, R>,
    mdia: &Inner,
    draft: &mut Draft,
) -> Result<(), Error> {
    while let Some(of) = reader.next(mdia)? {
        match &of.kind {
            b"mdhd" => {
                let data = reader.load(&of, HEAD)?;
                let (timescale, mut fields) = clock(&data, &of)?;
                let clock = (timescale, language(fields.u16()?));
                keep(&mut draft.clock, clock, &mut draft.again);
            }
            b"hdlr" => {
                let data = reader.load(&of, 24 + limits::NAME as u64)?;
                let mut fields = Fields {
                    data: &data,
                    at: of.at,
                };
                fields.take(8)?;
                let kind = match fields.take(4)? {
                    b"vide" => TrackKind::Video,
                    b"soun" => TrackKind::Audio,
                    b"subt" | b"text" | b"sbtl" | b"clcp" => TrackKind::Subtitle,
                    other => TrackKind::Other(std::array::from_fn(|i| other[i])),
                };
                fields.take(12)?;
                if draft.kind.is_none() {
                    draft.name = name(fields.data);
                }
                keep(&mut draft.kind, kind, &mut draft.again);
            }
            b"elng" => {
                let data = reader.load(&of, 4 + limits::LANGUAGE as u64)?;
                let mut fields = Fields {
                    data: &data,
                    at: of.at,
                };
                fields.full()?;
                let language = text(fields.data, limits::LANGUAGE);
                keep(&mut draft.language, language, &mut draft.again);
            }
            b"minf" => {
                keep(&mut draft.information, (), &mut draft.again);
                information(reader, &of, draft)?;
            }
            _ => {}
        }
        reader.pass(&of)?;
    }
    Ok(())
}

/// The language of `mdhd`: three letters of five bits each.
fn language(code: u16) -> String {
    let letters = [code >> 10, code >> 5, code].map(|c| (c & 0x1f) as u8);
    if letters.iter().all(|c| (1..=26).contains(c)) {
        letters.iter().map(|c| char::from(c + 0x60)).collect()
    } else {
        "und".into()
    }
}

/// The name of a track: a string that ends at a zero byte, or one of the
/// older kind that begins with its length and has no zero.
fn name(data: &[u8]) -> Option<String> {
    let data = match data.split_first() {
        Some((&len, rest)) if usize::from(len) == rest.len() && !rest.contains(&0) => rest,
        _ => data,
    };
    text(data, limits::NAME)
}

/// A string that ends at a zero byte, or with `data`; `None` for an empty
/// one. What is no text in it becomes longer, and `most` bytes are kept.
fn text(data: &[u8], most: usize) -> Option<String> {
    let text = data.split(|&b| b == 0).next().unwrap_or_default();
    let mut text = String::from_utf8_lossy(text).into_owned();
    text.truncate(text.floor_char_boundary(most));
    text.shrink_to_fit();
    (!text.is_empty()).then_some(text)
}

/// `minf` (8.4.4).
fn information<R: Read>(
    reader: &mut Reader<'_, R>,
    minf: &Inner,
    draft: &mut Draft,
) -> Result<(), Error> {
    while let Some(of) = reader.next(minf)? {
        match &of.kind {
            b"dinf" => {
                keep(&mut draft.places, (), &mut draft.again);
                while let Some(of) = reader.next(&of)? {
                    if &of.kind == b"dref" {
                        let references = references(reader, &of)?;
                        keep(&mut draft.references, references, &mut draft.again);
                    }
                    reader.pass(&of)?;
                }
            }
            b"stbl" => {
                keep(&mut draft.samples, (), &mut draft.again);
                samples(reader, &of, draft)?;
            }
            _ => {}
        }
        reader.pass(&of)?;
    }
    Ok(())
}

/// `dref` (8.7.2): of each entry whether it is this file; `None` where there
/// are too many. No name of another file is looked at.
fn references<R: Read>(
    reader: &mut Reader<'_, R>,
    dref: &Inner,
) -> Result<Option<Vec<bool>>, Error> {
    let head: [u8; 8] = reader.input.fields(dref)?;
    let count = uint(&head[4..]);
    let mut here = Vec::new();
    while let Some(of) = reader.next(dref)? {
        if here.len() == limits::ENTRIES {
            return Ok(None);
        }
        let [.., flags]: [u8; 4] = reader.input.fields(&of)?;
        here.push(flags & 1 != 0);
        reader.pass(&of)?;
    }
    if here.len() as u64 != count {
        return Err(Error::damaged(dref.at, Fault::Count));
    }
    Ok(Some(here))
}

/// `stbl` (8.5.1). The tables of a track that is not read are passed over.
fn samples<R: Read>(
    reader: &mut Reader<'_, R>,
    stbl: &Inner,
    draft: &mut Draft,
) -> Result<(), Error> {
    while let Some(of) = reader.next(stbl)? {
        let read = draft.may_be_read();
        if &of.kind == b"stsd" {
            let data = reader.whole(&of)?;
            let entries = entries(&data, &of, read)?;
            keep(&mut draft.entries, entries, &mut draft.again);
        } else if read {
            match table(reader, &of, draft) {
                // whether it matters is known with the kind of the track
                Err(error @ Error::Damaged { .. }) if draft.kind.is_none() => {
                    draft.fault.get_or_insert(error);
                }
                done => done?,
            }
        }
        reader.pass(&of)?;
    }
    Ok(())
}

/// A table of the samples, if `of` is one.
fn table<R: Read>(reader: &mut Reader<'_, R>, of: &Inner, draft: &mut Draft) -> Result<(), Error> {
    match &of.kind {
        b"stsz" => {
            let head: [u8; 12] = reader.input.fields(of)?;
            let size = uint(&head[4..8]) as u32;
            let count = uint(&head[8..]) as u32;
            let each = if size == 0 { (count, 32) } else { (0, 32) };
            let table = held(reader, of, each)?;
            let sizes = if size == 0 {
                Sizes::Each(table)
            } else {
                Sizes::One { size, count }
            };
            keep(&mut draft.sizes, sizes, &mut draft.again);
        }
        b"stz2" => {
            let head: [u8; 12] = reader.input.fields(of)?;
            let bits = u32::from(head[7]);
            if !matches!(bits, 4 | 8 | 16) {
                return Err(Error::damaged(of.at, Fault::SampleTables));
            }
            let table = held(reader, of, (uint(&head[8..]) as u32, bits))?;
            keep(&mut draft.sizes, Sizes::Each(table), &mut draft.again);
        }
        b"stco" | b"co64" | b"stsc" | b"stts" => {
            let head: [u8; 8] = reader.input.fields(of)?;
            let (slot, bits) = match &of.kind {
                b"stco" => (&mut draft.offsets, 32),
                b"co64" => (&mut draft.offsets, 64),
                b"stsc" => (&mut draft.chunks, 96),
                _ => (&mut draft.times, 64),
            };
            let table = held(reader, of, (uint(&head[4..]) as u32, bits))?;
            keep(slot, table, &mut draft.again);
        }
        _ => {}
    }
    Ok(())
}

fn held<R: Read>(
    reader: &mut Reader<'_, R>,
    of: &Inner,
    entries: (u32, u32),
) -> Result<Table, Error> {
    Table::read(reader.input, (of.at, of.end), entries, &mut reader.tables)
}

/// `stsd` (8.5.2). Of a track that is not `read` only the first type is
/// looked at.
fn entries(data: &[u8], stsd: &Inner, read: bool) -> Result<Entries, Error> {
    let mut fields = Fields { data, at: stsd.at };
    let (version, _) = fields.full()?;
    let mut of = Entries {
        count: fields.u32()?,
        first: fields
            .data
            .get(4..8)
            .map(|kind| std::array::from_fn(|i| kind[i])),
        ..Entries::default()
    };
    if !read {
        return Ok(of);
    }
    if of.count as usize > limits::ENTRIES {
        of.refused = Some(Unsupported::TooManyEntries);
        return Ok(of);
    }
    let (mut next, mut found) = (8, 0);
    let mut encrypted = false;
    let mut mixed = false;
    let mut broken = false;
    // offsets of errors are not used: whatever is wrong refuses the track
    while let Ok(Some(entry)) = child(data, next, 0) {
        next = entry.end();
        found += 1;
        mixed |= Some(entry.kind) != of.first;
        encrypted |= &entry.kind == b"enca";
        // a version of the older format has more fields before the boxes; in
        // an `stsd` of version 1 the same number means something else
        // (12.2.3)
        let more = match entry.data.get(8..10) {
            Some([0, 1]) if version == 0 => 16,
            Some([0, 2]) if version == 0 => 36,
            _ => 0,
        };
        let Some(reference) = entry.data.get(6..8) else {
            broken = true;
            continue;
        };
        of.references.push(uint(reference) as u16);
        let mut next = 28 + more;
        if entry.data.len() < next {
            broken = true;
            continue;
        }
        // the older format may end the boxes with a size of 0
        while entry.data[next..].iter().any(|&b| b != 0) {
            let Ok(Some(inside)) = child(entry.data, next, 0) else {
                broken = true;
                break;
            };
            encrypted |= &inside.kind == b"sinf";
            next = inside.end();
        }
    }
    let known = of.first.and_then(Codec::of);
    broken |= found != of.count || found == 0;
    broken |= next != data.len();
    of.refused = if encrypted {
        Some(Unsupported::Encrypted)
    } else if known.is_none() && of.first.is_some() {
        Some(Unsupported::Codec)
    } else if mixed {
        Some(Unsupported::Mixed)
    } else {
        broken.then_some(Unsupported::SampleEntry)
    };
    Ok(of)
}

/// The track, and its tables when it can be read.
fn finish(draft: Draft, trak: &Inner) -> Result<(Track, Option<Tables>), Error> {
    let (id, enabled) = draft.head.unwrap_or_default();
    if id == 0 {
        return Err(Error::damaged(trak.at, Fault::TrackId));
    }
    let kind = draft.kind.unwrap_or(TrackKind::Other([0; 4]));
    if let Some(error) = draft.fault
        && kind == TrackKind::Audio
    {
        return Err(error);
    }
    let entries = draft.entries.unwrap_or_default();
    let codec = entries.first.and_then(Codec::of);
    let (timescale, language) = draft.clock.unwrap_or((0, "und".into()));
    let external = |here: &Vec<bool>| {
        let is_here = |&at: &u16| here.get(usize::from(at).wrapping_sub(1)) == Some(&true);
        !entries.references.iter().all(is_here)
    };
    let tables = match (draft.sizes, draft.offsets, draft.chunks, draft.times) {
        (Some(sizes), Some(offsets), Some(chunks), Some(times)) => Some(Tables {
            sizes,
            offsets,
            chunks,
            times,
        }),
        _ => None,
    };
    // what a track is comes before what is wrong with it
    let unsupported = if kind != TrackKind::Audio {
        Some(Unsupported::NotAudio)
    } else if let Some(why @ (Unsupported::Encrypted | Unsupported::Codec)) = entries.refused {
        Some(why)
    } else if draft.again {
        Some(Unsupported::Repeated)
    } else if entries.refused.is_some() {
        entries.refused
    } else if entries.first.is_none() {
        Some(Unsupported::SampleEntry)
    } else if matches!(draft.references, Some(None)) {
        Some(Unsupported::TooManyEntries)
    } else if draft.references.flatten().as_ref().is_none_or(external) {
        Some(Unsupported::External)
    } else if timescale == 0 {
        Some(Unsupported::Timescale)
    } else if tables.is_none() {
        Some(Unsupported::NoTables)
    } else {
        None
    };
    let track = Track {
        id,
        kind,
        language: draft.language.flatten().unwrap_or(language),
        name: draft.name,
        codec_id: entries
            .first
            .map(|kind| String::from_utf8_lossy(&kind).into_owned())
            .unwrap_or_default(),
        codec,
        enabled,
        timescale,
        edits: draft.edits,
        unsupported,
        entries: entries.count,
    };
    let tables = tables.filter(|_| unsupported.is_none());
    Ok((track, tables.map(Tables::whole_or_none)))
}

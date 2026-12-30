//! The samples a `moov` lists (ISO/IEC 14496-12, 8.6.1 and 8.7): where
//! each of them is, how large and when, out of five tables that are read a
//! page at a time.

use std::io::Read;

use crate::boxes::uint;
use crate::error::{Error, Fault};
use crate::input::Input;
use crate::limits;

/// A sample, from either of the two places that list them.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Sample {
    pub place: u64,
    pub size: u32,
    /// Its decoding time in ticks; `None` where the file states none, or
    /// one that is beyond any time.
    pub time: Option<u64>,
    pub duration: u32,
    /// It is the first of a chunk or of a track run.
    pub first: bool,
    /// The box that says where it is.
    pub from: u64,
}

/// Where the entries of a table are.
#[derive(Debug, Clone)]
enum Place {
    /// In the input, which can seek.
    Input(u64),
    /// In memory, in parts of [`limits::PAGE`].
    Memory(Vec<Vec<u8>>),
    /// Nowhere: they are more than is held of an input that cannot seek.
    Passed,
}

/// The entries of a box, whose number has been held against its size.
#[derive(Debug, Clone)]
pub(crate) struct Table {
    /// Where the box begins.
    pub at: u64,
    pub count: u32,
    /// The size of an entry.
    bits: u32,
    place: Place,
}

impl Table {
    /// The table of `count` entries at the place the input stands at, in the
    /// box at `at` that ends at `end`. What is held of it comes off `room`.
    pub fn read<R: Read>(
        input: &mut Input<R>,
        (at, end): (u64, u64),
        (count, bits): (u32, u32),
        room: &mut u64,
    ) -> Result<Self, Error> {
        let bytes = (u64::from(count) * u64::from(bits)).div_ceil(8);
        if bytes != end - input.offset() {
            return Err(Error::damaged(at, Fault::Count));
        }
        let place = if input.seekable() {
            Place::Input(input.offset())
        } else if let Some(left) = room.checked_sub(bytes) {
            *room = left;
            let mut pages: Vec<Vec<u8>> = Vec::new();
            input.pieces(bytes, |mut piece| {
                while !piece.is_empty() {
                    let page = match pages.last_mut() {
                        Some(page) if page.len() < limits::PAGE => page,
                        _ => {
                            let left = bytes - (pages.len() * limits::PAGE) as u64;
                            let long = left.min(limits::PAGE as u64) as usize;
                            pages.push(Vec::with_capacity(long));
                            continue;
                        }
                    };
                    let n = piece.len().min(limits::PAGE - page.len());
                    page.extend_from_slice(&piece[..n]);
                    piece = &piece[n..];
                }
            })?;
            Place::Memory(pages)
        } else {
            Place::Passed
        };
        Ok(Self {
            at,
            count,
            bits,
            place,
        })
    }

    /// The bytes of `room` it took.
    fn held(&self) -> u64 {
        match &self.place {
            Place::Memory(pages) => pages.iter().map(|page| page.len() as u64).sum(),
            _ => 0,
        }
    }

    fn bytes(&self) -> u64 {
        (u64::from(self.count) * u64::from(self.bits)).div_ceil(8)
    }

    /// Fills `out` from the byte `from` of the table on, which has them.
    fn load<R: Read>(&self, input: &mut Input<R>, from: u64, out: &mut [u8]) -> Result<(), Error> {
        match &self.place {
            Place::Input(at) => input.read_at(at + from, out),
            Place::Memory(pages) => {
                let (mut from, mut done) = (from as usize, 0);
                while done < out.len() {
                    let page = &pages[from / limits::PAGE][from % limits::PAGE..];
                    let n = page.len().min(out.len() - done);
                    out[done..done + n].copy_from_slice(&page[..n]);
                    done += n;
                    from += n;
                }
                Ok(())
            }
            Place::Passed => unreachable!("a track whose tables were passed over is not read"),
        }
    }
}

/// A table that is read from its first entry to its last.
#[derive(Debug)]
struct Column {
    table: Table,
    next: u32,
    /// A part of the table, and the byte of it this begins at.
    page: Vec<u8>,
    from: u64,
    most: usize,
}

impl Column {
    fn new(table: Table, most: usize) -> Self {
        Self {
            table,
            next: 0,
            page: Vec::new(),
            from: 0,
            most,
        }
    }

    /// The next entry; `None` behind the last.
    fn entry<R: Read>(&mut self, input: &mut Input<R>) -> Result<Option<&[u8]>, Error> {
        if self.next == self.table.count {
            return Ok(None);
        }
        let from = u64::from(self.next) * u64::from(self.table.bits) / 8;
        let len = self.table.bits.div_ceil(8) as usize;
        self.next += 1;
        if from + len as u64 > self.from + self.page.len() as u64 {
            let rest = self.table.bytes() - from;
            self.page.resize(rest.min(self.most as u64) as usize, 0);
            self.table.load(input, from, &mut self.page)?;
            self.from = from;
        }
        let at = (from - self.from) as usize;
        Ok(Some(&self.page[at..at + len]))
    }

    /// The next entry as one number.
    fn number<R: Read>(&mut self, input: &mut Input<R>) -> Result<Option<u64>, Error> {
        let nibble = self.table.bits == 4;
        let high = self.next.is_multiple_of(2);
        Ok(self.entry(input)?.map(|entry| match (nibble, high) {
            (true, true) => uint(entry) >> 4,
            (true, false) => uint(entry) & 0xf,
            _ => uint(entry),
        }))
    }

    /// The next entry of `N` numbers of 32 bits.
    fn numbers<const N: usize, R: Read>(
        &mut self,
        input: &mut Input<R>,
    ) -> Result<Option<[u32; N]>, Error> {
        Ok(self
            .entry(input)?
            .map(|entry| std::array::from_fn(|i| uint(&entry[4 * i..4 * i + 4]) as u32)))
    }
}

/// `stsz` or `stz2`.
#[derive(Debug, Clone)]
pub(crate) enum Sizes {
    /// All samples are of one size.
    One {
        size: u32,
        count: u32,
    },
    Each(Table),
}

/// The tables of a track.
#[derive(Debug, Clone)]
pub(crate) struct Tables {
    pub sizes: Sizes,
    /// `stco` or `co64`.
    pub offsets: Table,
    /// `stsc`.
    pub chunks: Table,
    /// `stts`.
    pub times: Table,
}

impl Tables {
    fn all(&self) -> impl Iterator<Item = &Table> {
        let sizes = match &self.sizes {
            Sizes::Each(table) => Some(table),
            Sizes::One { .. } => None,
        };
        [&self.offsets, &self.chunks, &self.times]
            .into_iter()
            .chain(sizes)
    }

    /// The bytes that are held of them.
    pub fn held(&self) -> u64 {
        self.all().map(Table::held).sum()
    }

    /// The tables without what is held of them where that is not all: they
    /// cannot be read, and what they hold is room for others.
    pub fn whole_or_none(mut self) -> Self {
        if self.passed() {
            let sizes = match &mut self.sizes {
                Sizes::Each(table) => Some(table),
                Sizes::One { .. } => None,
            };
            [&mut self.offsets, &mut self.chunks, &mut self.times]
                .into_iter()
                .chain(sizes)
                .for_each(|table| table.place = Place::Passed);
        }
        self
    }

    /// Whether one of them was too large to be held.
    pub fn passed(&self) -> bool {
        self.all().any(|table| matches!(table.place, Place::Passed))
    }

    fn samples(&self) -> u32 {
        match &self.sizes {
            Sizes::One { count, .. } => *count,
            Sizes::Each(table) => table.count,
        }
    }

    /// Whether the tables agree: every chunk has samples, all of them
    /// together are the samples there are sizes for, and every sample entry
    /// that is named is one of `entries`.
    pub fn check<R: Read>(&self, input: &mut Input<R>, entries: u32) -> Result<(), Error> {
        let wrong = Error::damaged(self.chunks.at, Fault::SampleTables);
        let mut column = Column::new(self.chunks.clone(), limits::SMALL_PAGE);
        let mut before: Option<(u32, u32)> = None;
        let mut samples = 0u64;
        let mut add = |of: Option<(u32, u32)>, next: u32| {
            let (first, each) = of.unwrap_or((next, 0));
            let chunks = u64::from(next - first);
            samples = samples.checked_add(chunks * u64::from(each))?;
            Some(())
        };
        while let Some([first, each, entry]) = column.numbers(input)? {
            let follows = before.map_or(first == 1, |(last, _)| first > last);
            let sound = follows
                && first <= self.offsets.count
                && each > 0
                && (1..=entries).contains(&entry);
            if !sound {
                return Err(wrong);
            }
            add(before, first).ok_or(wrong.clone())?;
            before = Some((first, each));
        }
        if before.is_none() && self.offsets.count > 0 {
            return Err(wrong);
        }
        // a count of 2^32 - 1 is no number of chunks an input can hold
        let end = self.offsets.count.checked_add(1).ok_or(wrong.clone())?;
        add(before, end).ok_or(wrong.clone())?;
        if samples != u64::from(self.samples()) {
            return Err(wrong);
        }
        Ok(())
    }
}

/// The samples of the tables of a track, in order.
#[derive(Debug)]
pub(crate) struct MovieSamples {
    size: Option<u32>,
    sizes: Option<Column>,
    offsets: Column,
    chunks: Column,
    times: Column,
    /// The samples that are left.
    left: u32,
    /// The samples left in the chunk, and where the next of them is.
    in_chunk: u32,
    place: u64,
    /// The chunk that is read, counted from 1.
    chunk: u32,
    /// How many samples a chunk has, and from which chunk on it is another
    /// number.
    each: u32,
    after: Option<[u32; 3]>,
    /// The samples left of an entry of `stts`, and their duration.
    timed: u32,
    duration: u32,
    /// The time of the next sample.
    pub time: Option<u64>,
}

impl MovieSamples {
    /// The samples of `tables`, which [`Tables::check`] found to agree.
    pub fn new<R: Read>(tables: Tables, input: &mut Input<R>) -> Result<Self, Error> {
        let left = tables.samples();
        let (size, sizes) = match tables.sizes {
            Sizes::One { size, .. } => (Some(size), None),
            Sizes::Each(table) => (None, Some(Column::new(table, limits::PAGE))),
        };
        let mut chunks = Column::new(tables.chunks, limits::SMALL_PAGE);
        let after = chunks.numbers(input)?;
        Ok(Self {
            size,
            sizes,
            offsets: Column::new(tables.offsets, limits::PAGE),
            chunks,
            times: Column::new(tables.times, limits::SMALL_PAGE),
            left,
            in_chunk: 0,
            place: 0,
            chunk: 0,
            each: 0,
            after,
            timed: 0,
            duration: 0,
            time: Some(0),
        })
    }

    pub fn next<R: Read>(&mut self, input: &mut Input<R>) -> Result<Option<Sample>, Error> {
        if self.left == 0 {
            return Ok(None);
        }
        let from = self.offsets.table.at;
        let wrong = Error::damaged(from, Fault::SampleTables);
        let first = self.in_chunk == 0;
        if first {
            self.chunk += 1;
            if let Some([chunk, each, _]) = self.after
                && chunk == self.chunk
            {
                self.each = each;
                self.after = self.chunks.numbers(input)?;
            }
            // the tables agreed when the track was opened, and a file that
            // is written to meanwhile may not
            self.place = self.offsets.number(input)?.ok_or(wrong.clone())?;
            self.in_chunk = self.each;
        }
        let size = match (self.size, &mut self.sizes) {
            (Some(size), _) => size,
            (None, Some(sizes)) => sizes.number(input)?.ok_or(wrong)? as u32,
            (None, None) => return Err(wrong),
        };
        while self.timed == 0
            && let Some([count, duration]) = self.times.numbers(input)?
        {
            self.timed = count;
            self.duration = duration;
        }
        let time = self.time.filter(|_| self.timed > 0);
        if self.timed > 0 {
            self.timed -= 1;
            self.time = self
                .time
                .and_then(|time| time.checked_add(u64::from(self.duration)));
        } else {
            self.time = None;
        }
        let place = self.place;
        // beyond the end of any input, which is found where it is looked for
        self.place = place.saturating_add(u64::from(size));
        self.in_chunk = self.in_chunk.saturating_sub(1);
        self.left -= 1;
        Ok(Some(Sample {
            place,
            size,
            time,
            duration: self.duration,
            first,
            from,
        }))
    }
}

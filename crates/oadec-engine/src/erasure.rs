//! Which bytes of an E-AC-3 stream are a syncframe whose own header does not
//! say so.
//!
//! A framer goes by the header of a syncframe: a damaged one costs the frame,
//! or, where it says a size too large, the sound frames it takes in. The
//! place of the frame is then lost with it, and everything after it is early.
//! What is known of the stream so far can still tell that the frame is there:
//! which substream comes next in an access unit, and what its header looks
//! like ([`Units`]). Two things are taken for proof:
//!
//! - **the body.** The checksum of a syncframe covers its header but for the
//!   sync word. Where the header the place has always had, put in front of
//!   the bytes as they came, makes the checksum hold, the bytes are that
//!   frame. The frames so proved have to cover everything up to the next
//!   frame that stands by itself, in one way only.
//! - **the place.** Where the body is overwritten too, in a stream of E-AC-3
//!   frames that has had the same sizes for [`STEADY`] access units, the one
//!   under way among them: the first sound frame after the damage is as far
//!   away as the sizes of the frames that belong before it, it is the one
//!   that belongs there, and what follows it goes on so. On an AC-3 core this
//!   is so for its one dependent alone, between two sound cores.
//!
//! Anything else is not a frame, and none is made of it. No byte is changed:
//! the header of the place goes into the checksum and to the decoder, which
//! reads nothing else of the frame (`FrameInput::lost`).
//!
//! What is decided is a function of the bytes and of whether the stream has
//! ended, whatever pieces it came in: a look past the bytes in hand waits.

use std::cell::Cell;

use oadec_eac3::frame::{CRC16, crc_ok};
use oadec_eac3::program::dependent_locations;
use oadec_eac3::{Bsi, FrameHeader, StreamType, Syntax, find_sync};

/// The access units in a row that must have had the same frame sizes before
/// a frame is told by its place alone.
const STEADY: u32 = 8;

/// The longest damage in which frames are told by their place alone. The
/// frames at its two ends may be damaged in part.
const LONGEST_MICROS: u64 = 2_000_000;

/// The most bytes looked at from the first damaged one.
const WINDOW: usize = 4 << 20;

/// The bytes a header is read from, and those put in front of a body.
const LEAD: usize = 8;

/// The least and the most a syncframe holds. The fields an E-AC-3 frame
/// cannot be without, those of one channel and one block, take 14 bytes (ETSI
/// TS 102 366, clause E.1.2). A frame proved by its body has as many bytes of
/// its own as it is given, so that its checksum is not that of the header
/// alone.
const SMALLEST: usize = 2 * LEAD;
const LARGEST: usize = 4096;

/// The most frames proved by their bodies in a row.
const IN_A_ROW: usize = 256;

/// How far from the first damaged byte the frames are looked for whose
/// levels are tried where those from before the damage prove nothing, and how
/// far behind a frame that reads as AC-3 the sound one that says if it is.
const AHEAD: usize = 64 << 10;

/// What a header that does not read counts for in bytes of checksums: about
/// as long as it takes to find that out.
const UNREAD: usize = 256;

/// The most candidates for the first sound frame after a damage.
const CANDIDATES: usize = 64;

/// The most frame sizes kept of a substream whose frames are not all of one,
/// and the most values of its levels.
const SIZES: usize = 4;
const LEVELS: usize = 4;

/// The last three of the first bytes of a frame.
type Levels = [u8; 3];

/// A look at bytes that have not come: how many are needed, from where the
/// look began.
type Waits<T> = Result<T, usize>;

/// Bytes of the stream from one place on.
#[derive(Debug, Clone, Copy)]
pub(crate) struct View<'a> {
    pub(crate) data: &'a [u8],
    /// The stream ends with them.
    pub(crate) over: bool,
    /// The bytes whose checksum may still be computed. Where there are none
    /// left nothing is proved, so that bytes made to look like frames cost
    /// little more than the reading of them.
    pub(crate) left: &'a Cell<usize>,
}

#[cfg(test)]
thread_local! {
    /// The headers that did not read.
    static UNREADS: Cell<usize> = const { Cell::new(0) };
}

impl<'a> View<'a> {
    /// `len` bytes from `at`, or `None` where the stream has not that many.
    fn get(&self, at: usize, len: usize) -> Waits<Option<&'a [u8]>> {
        match self.data.get(at..at + len) {
            None if !self.over => Err(at + len),
            bytes => Ok(bytes),
        }
    }

    /// Whether the checksum of `bytes` more may be computed.
    fn spend(&self, bytes: usize) -> bool {
        let left = self.left.get().checked_sub(bytes);
        self.left.set(left.unwrap_or(0));
        left.is_some()
    }

    /// The header at `at`, if one reads there.
    fn header(&self, at: usize) -> Waits<Option<FrameHeader>> {
        let header = self.get(at, LEAD)?.and_then(|b| FrameHeader::parse(b).ok());
        if header.is_none() {
            self.spend(UNREAD);
            #[cfg(test)]
            UNREADS.set(UNREADS.get() + 1);
        }
        Ok(header)
    }

    /// Whether the frame `header` says begins at `at` is whole and its
    /// checksum proves it.
    fn sound(&self, at: usize, header: &FrameHeader) -> Waits<bool> {
        Ok(self.get(at, header.frame_bytes)?.is_some_and(|bytes| {
            has_body(bytes) && self.spend(bytes.len()) && crc_ok(bytes, header)
        }))
    }

    /// The place of the sound frame at `at`.
    fn slot(&self, at: usize, header: &FrameHeader) -> Option<Slot> {
        Slot::of(self.data.get(at..at + header.frame_bytes)?, header)
    }

    /// The first sync word from `from` on and up to `limit`.
    fn sync_from(&self, from: usize, limit: usize) -> Waits<Option<usize>> {
        match find_sync(self.data, from) {
            Some(at) => Ok((at <= limit).then_some(at)),
            None if self.over || self.data.len() > limit + 1 => Ok(None),
            // twice as many, so that a long wait is not looked through at
            // every piece that comes
            None => Err((2 * self.data.len()).max(LARGEST).min(limit + 2)),
        }
    }

    /// The syntax of the first sound frame from `from` on, looked for at no
    /// more than [`CANDIDATES`] sync words: every frame that reads as AC-3 may
    /// ask for it.
    fn syntax_from(&self, mut from: usize) -> Waits<Option<Syntax>> {
        let limit = from + AHEAD;
        for _ in 0..CANDIDATES {
            let Some(at) = self.sync_from(from, limit)? else {
                return Ok(None);
            };
            if let Some(header) = self.header(at)?
                && self.sound(at, &header)?
            {
                return Ok(Some(header.syntax));
            }
            from = at + 1;
        }
        Ok(None)
    }

    /// The first sound frame from `from` on and up to `limit`.
    fn sound_from(&self, mut from: usize, limit: usize) -> Waits<Option<(usize, FrameHeader)>> {
        for _ in 0..CANDIDATES {
            let header = loop {
                let Some(at) = self.sync_from(from, limit)? else {
                    return Ok(None);
                };
                from = at + 1;
                if let Some(header) = self.header(at)? {
                    break header;
                }
                if self.left.get() == 0 {
                    return Ok(None);
                }
            };
            if self.sound(from - 1, &header)? {
                return Ok(Some((from - 1, header)));
            }
        }
        Ok(None)
    }
}

/// Whether a frame has a body for its checksum to prove: bytes enough of its
/// own behind the first [`LEAD`], and not one value over and over. A sync word
/// in front of zeros reads as a frame of AC-3 whose checksums hold.
fn has_body(bytes: &[u8]) -> bool {
    bytes.len() >= SMALLEST && bytes[LEAD..].iter().any(|&byte| byte != bytes[LEAD])
}

/// Whether `bytes` are the whole frame `header` says, its checksum holds and
/// there is something for it to prove.
pub(crate) fn is_sound(bytes: &[u8], header: &FrameHeader) -> bool {
    bytes.len() >= header.frame_bytes && has_body(bytes) && crc_ok(bytes, header)
}

/// The place of a substream's frame in the access unit.
#[derive(Debug, Clone)]
struct Slot {
    /// The header of the last frame here that was sound.
    header: FrameHeader,
    /// The first bytes of that frame.
    lead: [u8; LEAD],
    /// What the last three of them have been, the last first: levels, which
    /// an encoder may change from frame to frame.
    levels: [Option<Levels>; LEVELS],
    chanmap: Option<u16>,
    /// The sizes frames here have had, the last first; 0 where there were
    /// not so many.
    sizes: [u16; SIZES],
}

impl Slot {
    /// The place of a sound frame, or `None` where its channels cannot be
    /// told.
    fn of(bytes: &[u8], header: &FrameHeader) -> Option<Self> {
        let chanmap = if header.stream_type == StreamType::Dependent {
            let bsi = Bsi::parse(bytes, header).ok()?;
            dependent_locations(header, &bsi).ok()?;
            bsi.chanmap
        } else {
            None
        };
        let mut sizes = [0; SIZES];
        sizes[0] = header.frame_bytes as u16;
        let lead: [u8; LEAD] = *bytes.first_chunk()?;
        let mut levels = [None; LEVELS];
        levels[0] = Some([lead[5], lead[6], lead[7]]);
        Some(Self {
            header: header.clone(),
            lead,
            levels,
            chanmap,
            sizes,
        })
    }

    /// Adds the sizes and the levels `before` had to those of this frame.
    fn remember(&mut self, before: &Self) {
        let mut n = 1;
        for &size in &before.sizes {
            if n < SIZES && size != 0 && size != self.sizes[0] {
                self.sizes[n] = size;
                n += 1;
            }
        }
        let now = self.levels[0];
        let was = before.levels.iter().filter(|&&level| level != now);
        for (level, &was) in self.levels[1..].iter_mut().zip(was) {
            *level = was;
        }
    }

    fn sizes(&self) -> impl Iterator<Item = usize> + '_ {
        self.sizes
            .iter()
            .take_while(|&&size| size != 0)
            .map(|&size| usize::from(size))
    }

    /// The header of a frame here of `size` bytes.
    fn sized(&self, size: usize) -> FrameHeader {
        let mut header = self.header.clone();
        header.frame_bytes = size;
        header
    }

    /// Whether `header` is of the substream of this place.
    fn is_of(&self, header: &FrameHeader) -> bool {
        let key = |h: &FrameHeader| (h.syntax, h.stream_type, h.substream_id);
        key(&self.header) == key(header)
    }

    /// Whether `header` differs from the one here in nothing but the size.
    fn is_like(&self, header: &FrameHeader) -> bool {
        self.is_of(header) && same_format(&self.header, header) && self.header.bsid == header.bsid
    }

    /// Whether the frame here is as the one of `other` was but for its size: in
    /// its format and its channels.
    fn is_another(&self, other: &Self) -> bool {
        self.is_like(&other.header) && self.chanmap == other.chanmap
    }

    /// Whether it is as long, too.
    fn repeats(&self, other: &Self) -> bool {
        self.is_another(other) && self.header.frame_bytes == other.header.frame_bytes
    }

    /// Whether `body`, the bytes of a frame as they came, are a frame of this
    /// place: whether its checksum holds with the header of the place, of
    /// which the size is that of `body`. The three bytes after the fields
    /// that place a frame hold levels an encoder may change from frame to
    /// frame, so they are tried as they came, but for the one that shares its
    /// byte with such a field, as they have been, and as they are `ahead`.
    fn proves(&self, view: View<'_>, body: &[u8], ahead: &[(FrameHeader, Levels)]) -> bool {
        let size = body.len();
        if self.header.syntax != Syntax::Eac3
            || size > LARGEST
            || !size.is_multiple_of(2)
            || !has_body(body)
        {
            return false;
        }
        let words = size / 2 - 1;
        let mut were = self.lead;
        were[2] = (were[2] & !7) | (words >> 8) as u8;
        were[3] = words as u8;
        let mut after = were;
        after[6..].copy_from_slice(&body[6..LEAD]);
        let mut came = after;
        came[5] = (were[5] & !7) | (body[5] & 7);
        let ahead = ahead.iter().filter(|(header, _)| self.is_like(header));
        let been = self.levels.iter().flatten();
        let been = been.chain(ahead.map(|(_, levels)| levels)).map(|levels| {
            let mut been = were;
            been[5..].copy_from_slice(levels);
            been
        });
        [came, after].into_iter().chain(been).any(|lead| {
            let state = CRC16.update_bytes(0, &lead[2..]);
            view.spend(size) && CRC16.update_bytes(state, &body[LEAD..]) == 0
        })
    }
}

/// Whether two headers say the same of the sound, as the decoder of the
/// programmes compares them.
fn same_format(a: &FrameHeader, b: &FrameHeader) -> bool {
    let format = |h: &FrameHeader| (h.fscod, h.fscod2, h.blocks, h.acmod, h.lfeon);
    format(a) == format(b)
}

/// Where a frame stands: at a place of the access unit that is under way, or
/// first in a new one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Place {
    At(usize),
    First,
}

impl Place {
    /// The place in the access unit of the frame after it.
    fn next(self) -> usize {
        match self {
            Self::At(k) => k + 1,
            Self::First => 1,
        }
    }
}

/// A frame whose own header does not read.
#[derive(Debug, Clone)]
pub(crate) struct Lost {
    /// The header of its place, with the size it was found to have.
    pub(crate) header: FrameHeader,
    pub(crate) chanmap: Option<u16>,
    place: Place,
    /// Its body or the frames after it prove it.
    pub(crate) proved: bool,
}

/// What the bytes at one place of the stream are.
#[derive(Debug)]
pub(crate) enum Verdict {
    /// That many bytes are needed to tell.
    Wait(usize),
    /// What the framer reads them as. `crc` says whether the checksum of the
    /// frame there holds, if it was read, `keep` that the frame is taken
    /// whatever follows it, and `followed` that nothing is known to follow it
    /// but a sync word or the end of the stream.
    AsRead {
        crc: Option<bool>,
        keep: bool,
        followed: bool,
    },
    /// These frames, one after the other.
    Lost(Vec<Lost>),
    /// No frame up to the sound one that many bytes on.
    Skip(usize),
}

/// The access units of the stream so far: what a frame can be told by.
#[derive(Debug, Default)]
pub(crate) struct Units {
    /// The last access unit of which every frame was sound.
    template: Vec<Slot>,
    /// The access units in a row, those with damage left out, that had the
    /// sizes and the channels of `template`.
    steady: u32,
    /// The frames of the access unit under way, if `whole`.
    unit: Vec<Slot>,
    /// Every frame of `unit` was sound, and nothing was between them.
    whole: bool,
    /// Every frame taken in the access unit under way, sound or not, was as
    /// long as that of its place in `template`, and the sound ones as they
    /// were: nothing says that another stream has begun.
    as_before: bool,
    /// The place in `template` of the frame that comes next; `None` where
    /// bytes were left out and it is not known.
    next: Option<usize>,
    /// The last independent substream.
    independent: Option<u8>,
}

impl Units {
    /// The access unit frames are told by. The first is one as soon as a
    /// frame of the second shows that it is whole, which is for the caller to
    /// see.
    fn shape(&self) -> &[Slot] {
        if self.template.is_empty() && self.whole {
            &self.unit
        } else {
            &self.template
        }
    }

    /// Whether there is an E-AC-3 frame to tell others by. A stream of AC-3
    /// alone is framed as it always was.
    fn armed(&self) -> bool {
        self.shape()
            .iter()
            .any(|slot| slot.header.syntax == Syntax::Eac3)
    }

    /// Whether an independent substream `id` begins an access unit: the ids
    /// ascend within one.
    fn opens(&self, id: u8) -> bool {
        self.independent.is_none_or(|last| id <= last)
            || self
                .template
                .first()
                .is_some_and(|slot| slot.header.substream_id == id)
    }

    /// The places a frame at `next` can have, the likeliest first.
    fn places(&self, next: usize) -> impl Iterator<Item = (Place, &Slot)> {
        let shape = self.shape();
        let first = if self.whole { self.unit.first() } else { None }.or_else(|| shape.first());
        shape
            .get(next)
            .map(|slot| (Place::At(next), slot))
            .into_iter()
            .chain(first.map(|slot| (Place::First, slot)))
    }

    /// Whether the access unit under way has every frame of `template`, all
    /// sound and as they were.
    fn repeats(&self) -> bool {
        self.whole
            && self.unit.len() == self.template.len()
            && self
                .unit
                .iter()
                .zip(&self.template)
                .all(|(a, b)| a.repeats(b))
    }

    /// The access unit under way is over.
    fn close(&mut self) {
        if !self.whole || self.unit.is_empty() {
            return;
        }
        self.steady = if self.repeats() { self.steady + 1 } else { 1 };
        std::mem::swap(&mut self.template, &mut self.unit);
    }

    /// An access unit begins, with a frame that is sound if `whole`.
    fn open(&mut self, id: u8, whole: bool) {
        self.close();
        self.unit.clear();
        self.whole = whole;
        self.independent = Some(id);
    }

    /// The one place in `template` of the substream of `header`.
    fn place_of(&self, header: &FrameHeader) -> Option<usize> {
        let mut of_it = self.template.iter().enumerate();
        let mut next = || of_it.find(|(_, slot)| slot.is_of(header));
        let (k, _) = next()?;
        next().is_none().then_some(k)
    }

    /// A sound frame was taken.
    pub(crate) fn sound(&mut self, bytes: &[u8], header: &FrameHeader) {
        let independent = header.stream_type != StreamType::Dependent;
        // behind bytes left out a programme that is not the first goes on
        // with an access unit whose first frames are gone
        let late = self.next.is_none() && self.place_of(header).is_some_and(|k| k > 0);
        let first = independent && !late && self.opens(header.substream_id);
        if first {
            self.open(header.substream_id, true);
        } else if independent {
            self.independent = Some(header.substream_id);
        }
        let at = self
            .next
            .filter(|&k| !first && self.template.get(k).is_some_and(|s| s.is_of(header)))
            .or_else(|| self.place_of(header));
        let Some(mut slot) = Slot::of(bytes, header) else {
            self.whole = false;
            self.as_before = false;
            self.next = None;
            return;
        };
        self.as_before = (first || self.as_before)
            && at.is_some_and(|k| (k == 0) == first && slot.repeats(&self.template[k]));
        if let Some(was) = at.map(|k| &self.template[k])
            && was.is_like(header)
        {
            slot.remember(was);
        }
        // a unit has an independent frame first and one frame of a substream
        self.whole &= !self.unit.is_empty() || first;
        self.whole &= independent
            || !self
                .unit
                .iter()
                .rev()
                .take_while(|s| s.header.stream_type == StreamType::Dependent)
                .any(|s| s.is_of(header));
        if self.whole {
            self.unit.push(slot);
        }
        self.next = at
            .map(|k| k + 1)
            .or_else(|| self.whole.then(|| self.unit.len().max(self.template.len())));
    }

    /// A frame was taken whose checksum fails, and whose header may be wrong:
    /// it has the place that comes next, if it is as long as a frame there has
    /// been, or else the one it says.
    pub(crate) fn failing(&mut self, header: &FrameHeader) {
        let place = self.next.and_then(|next| {
            self.places(next)
                .find(|(_, slot)| slot.sizes().any(|size| size == header.frame_bytes))
                .or_else(|| self.places(next).find(|(_, slot)| slot.is_of(header)))
                .map(|(place, slot)| (place, slot.sized(header.frame_bytes)))
        });
        // such a header does not say that an access unit is over early
        self.whole &=
            !self.template.is_empty() && self.next.is_some_and(|next| next >= self.template.len());
        match place {
            Some((place, header)) => self.taken(place, &header),
            None => self.gap(),
        }
    }

    /// The frame `lost` was taken.
    pub(crate) fn lost(&mut self, lost: &Lost) {
        self.taken(lost.place, &lost.header);
    }

    fn taken(&mut self, place: Place, header: &FrameHeader) {
        if place == Place::First {
            self.open(header.substream_id, false);
        } else if header.stream_type != StreamType::Dependent {
            self.independent = Some(header.substream_id);
        }
        self.whole = false;
        let as_long = |slot: &Slot| slot.header.frame_bytes == header.frame_bytes;
        self.as_before = (place == Place::First || self.as_before)
            && self.template.get(place.next() - 1).is_some_and(as_long);
        self.next = Some(place.next());
    }

    /// Bytes were left out.
    pub(crate) fn gap(&mut self) {
        self.whole = false;
        self.next = None;
    }

    /// What the bytes of `view` begin with. `edge` says that a frame ended
    /// where they begin.
    pub(crate) fn judge(&self, view: View<'_>, edge: bool) -> Verdict {
        self.verdict(view, edge).unwrap_or_else(Verdict::Wait)
    }

    fn verdict(&self, view: View<'_>, edge: bool) -> Waits<Verdict> {
        let as_read = |crc, followed| Verdict::AsRead {
            crc,
            keep: false,
            followed,
        };
        // the place of a frame here, if it is known and there is a way to
        // prove one
        let next = || self.next.filter(|_| edge && view.left.get() > 0);
        // where no checksum of a whole frame may be computed there is nothing
        // to add to what the framer reads
        if !self.armed() || view.left.get() < LARGEST || view.get(0, LEAD)?.is_none() {
            return Ok(as_read(None, true));
        }
        let (mut crc, mut cut, mut followed) = (None, false, true);
        if let Some(header) = view.header(0)? {
            let size = header.frame_bytes;
            if let Some(bytes) = view.get(0, size)? {
                followed = view
                    .get(size, 2)?
                    .is_none_or(|after| after == [0x0B, 0x77].as_slice());
                view.spend(size);
                let holds = crc_ok(bytes, &header);
                if holds && has_body(bytes) {
                    let keep = !self.template.is_empty()
                        || header.stream_type != StreamType::Dependent
                            && self.opens(header.substream_id);
                    return Ok(Verdict::AsRead {
                        crc: Some(true),
                        keep,
                        followed,
                    });
                }
                crc = Some(holds);
                if followed {
                    if let Some(next) = next()
                        && let Some(lost) = self.misled(view, next, &header)?
                    {
                        return Ok(Verdict::Lost(lost));
                    }
                    // No failing frame of AC-3 belongs to a stream of E-AC-3
                    // alone: its channels would be those of a header that is
                    // wrong. It has the place that comes next, as a failing
                    // one of E-AC-3 has, if a frame there has been as long.
                    // It is the first of AC-3 where a sound one follows, and
                    // may be where no sound frame does.
                    if !holds && self.is_foreign(&header) {
                        let after = view.syntax_from(size)?;
                        let next = self.next.filter(|_| edge);
                        if after.is_none_or(|syntax| syntax == Syntax::Eac3)
                            && let Some(lost) = next.and_then(|next| self.as_long(next, size))
                        {
                            return Ok(Verdict::Lost(vec![lost]));
                        }
                        if after == Some(Syntax::Eac3) {
                            return Ok(Verdict::Skip(size));
                        }
                    }
                    return Ok(as_read(crc, true));
                }
            } else {
                cut = true;
            }
        }
        if let Some(next) = next() {
            if let Some(lost) = self.by_body(view, next)? {
                return Ok(Verdict::Lost(lost));
            }
            if let Some(lost) = self.by_place(view, next)? {
                return Ok(Verdict::Lost(lost));
            }
        }
        // A size past the end of the stream is no reason to give up the
        // sound frames before it.
        if cut && let Some((at, _)) = view.sound_from(1, view.data.len())? {
            return Ok(Verdict::Skip(at));
        }
        Ok(as_read(crc, followed))
    }

    /// The frames from the first byte, where `next` comes next and `header`
    /// reads, if its checksum fails and it would mislead. Such a frame is what
    /// it says unless its body proves another size or another place, or its
    /// place does and the size is that of the place.
    fn misled(
        &self,
        view: View<'_>,
        next: usize,
        header: &FrameHeader,
    ) -> Waits<Option<Vec<Lost>>> {
        if let Some(lost) = self.by_body(view, next)? {
            return Ok(self.misleads(header, &lost[0].header).then_some(lost));
        }
        let place = self.template.get(next % self.template.len().max(1));
        if !place.is_some_and(|slot| {
            slot.header.frame_bytes == header.frame_bytes && self.misleads(header, &slot.header)
        }) {
            return Ok(None);
        }
        let Some(mut lost) = self.by_place(view, next)? else {
            return Ok(None);
        };
        // the frames after it have headers of their own to be judged by
        lost.truncate(1);
        Ok(self.comes_again(view, next)?.then_some(lost))
    }

    /// Whether the place `next` has a sound frame again after the one that the
    /// first byte begins, and every sound frame of the access units that follow
    /// is at its own place. If not, the stream may have changed at the damage.
    fn comes_again(&self, view: View<'_>, next: usize) -> Waits<bool> {
        let units = &self.template;
        let next = next % units.len();
        let mut at = units[next].header.frame_bytes;
        let mut again = false;
        let places = (next + 1..).map(|k| k % units.len());
        for k in places.take(STEADY as usize * units.len()) {
            let mut size = units[k].header.frame_bytes;
            if let Some(header) = view.header(at)?
                && view.sound(at, &header)?
            {
                let there = view
                    .slot(at, &header)
                    .is_some_and(|slot| slot.is_another(&units[k]));
                if !there {
                    return Ok(false);
                }
                again |= k == next;
                size = header.frame_bytes;
            }
            at += size;
        }
        Ok(again)
    }

    /// A frame of `size` bytes of the first place it can have where `next`
    /// comes next, if the place has had one as long.
    fn as_long(&self, next: usize, size: usize) -> Option<Lost> {
        let (place, slot) = self
            .places(next)
            .find(|(_, slot)| slot.sizes().any(|had| had == size))?;
        Some(Lost {
            header: slot.sized(size),
            chanmap: slot.chanmap,
            place,
            proved: false,
        })
    }

    /// Whether `header`, of a frame whose checksum fails, is one of AC-3 in a
    /// stream that has none.
    fn is_foreign(&self, header: &FrameHeader) -> bool {
        let shape = self.shape();
        header.syntax != Syntax::Eac3
            && !shape.is_empty()
            && shape.iter().all(|slot| slot.header.syntax == Syntax::Eac3)
    }

    /// Whether `header`, of a frame whose checksum fails, would have the frame
    /// taken for another than `proved`, which it is. The decoder of the
    /// programmes goes by the place of such a frame itself, but not where the
    /// header is that of another place, or of another type and format.
    fn misleads(&self, header: &FrameHeader, proved: &FrameHeader) -> bool {
        let kind = |h: &FrameHeader| (h.frame_bytes, h.syntax);
        let substream = |h: &FrameHeader| (h.stream_type, h.substream_id);
        kind(header) != kind(proved)
            || header.stream_type != proved.stream_type && !same_format(header, proved)
            || substream(header) != substream(proved)
                && self
                    .shape()
                    .iter()
                    .any(|slot| slot.is_of(header) && same_format(&slot.header, header))
    }

    /// Whether the frame at `at`, where `next` comes next, stands by itself:
    /// its header is that of its place and says a size it has had there, or
    /// it is of the substream and sound.
    fn stands(&self, view: View<'_>, at: usize, next: usize) -> Waits<bool> {
        let Some(header) = view.header(at)? else {
            return Ok(false);
        };
        let size = header.frame_bytes;
        let mut of_it = false;
        for (_, slot) in self.places(next) {
            if slot.is_like(&header) && slot.sizes().any(|s| s == size) {
                return Ok(true);
            }
            of_it |= slot.is_of(&header);
        }
        Ok(of_it && view.sound(at, &header)?)
    }

    /// The frames whose bodies prove them, from the first byte, where `next`
    /// comes next, to a frame that stands by itself or the end of the stream;
    /// `None` where there are none, or more than one way to have them.
    fn by_body(&self, view: View<'_>, next: usize) -> Waits<Option<Vec<Lost>>> {
        let search = |ahead: &[_]| -> Waits<_> {
            let mut search = Search {
                units: self,
                view,
                ahead,
                path: Vec::new(),
                found: None,
                ways: 0,
            };
            search.from(0, next)?;
            Ok((search.found, search.ways))
        };
        let (mut found, mut ways) = search(&[])?;
        if ways == 0 {
            let ahead = self.ahead(view)?;
            if !ahead.is_empty() {
                (found, ways) = search(&ahead)?;
            }
        }
        Ok(found.filter(|_| ways == 1 && view.left.get() > 0))
    }

    /// The levels of the first sound frame of every E-AC-3 substream behind
    /// the first byte that a place of its like does not remember: a level
    /// that changed with a damaged frame is that of the frames after it.
    fn ahead(&self, view: View<'_>) -> Waits<Vec<(FrameHeader, Levels)>> {
        let mut ahead = Vec::new();
        let mut waiting: Vec<&Slot> = self
            .shape()
            .iter()
            .filter(|slot| slot.header.syntax == Syntax::Eac3)
            .collect();
        let mut from = 1;
        while !waiting.is_empty()
            && let Some((at, header)) = view.sound_from(from, AHEAD)?
        {
            from = at + header.frame_bytes;
            // the dependents of two programmes may be alike: each frame is
            // that of one place
            let Some(k) = waiting.iter().position(|slot| slot.is_like(&header)) else {
                continue;
            };
            waiting.remove(k);
            let levels = [view.data[at + 5], view.data[at + 6], view.data[at + 7]];
            let new = |slot: &Slot| slot.is_like(&header) && !slot.levels.contains(&Some(levels));
            if self.shape().iter().any(new) {
                ahead.push((header, levels));
            }
        }
        Ok(ahead)
    }

    /// The frames that belong between the first byte, where `next` comes
    /// next, and the first sound frame after it, if they are as long as that
    /// is far, it is the one that comes after them, and the stream goes on
    /// from it.
    ///
    /// A core of AC-3 is not told by its place, so that on one its dependent
    /// is, if it is the only one, and no more than that.
    fn by_place(&self, view: View<'_>, next: usize) -> Waits<Option<Vec<Lost>>> {
        let units = &self.template;
        let steady = self.steady + u32::from(self.repeats());
        if steady < STEADY || !self.as_before {
            return Ok(None);
        }
        let on_ac3 = units.iter().any(|s| s.header.syntax != Syntax::Eac3);
        if on_ac3
            && !(self.whole
                && next == 1
                && units.len() == 2
                && units[1].header.stream_type == StreamType::Dependent)
        {
            return Ok(None);
        }
        let one = &units[0].header;
        let micros = one.samples() as u64 * 1_000_000 / u64::from(one.sample_rate.max(1));
        let most = (LONGEST_MICROS / micros.max(1) + 2) as usize;
        // where each frame would end
        let mut ends = Vec::new();
        let (mut end, mut k) = (0, next % units.len());
        let mut touched = 1;
        while touched <= most && end < WINDOW && !(on_ac3 && touched > 1) {
            end += units[k].header.frame_bytes;
            ends.push(end);
            k = (k + 1) % units.len();
            touched += usize::from(k == 0);
        }
        let Some((at, header)) = view.sound_from(1, end)? else {
            return Ok(None);
        };
        let Ok(last) = ends.binary_search(&at) else {
            return Ok(None);
        };
        let after = (next + last + 1) % units.len();
        let goes_on = view
            .slot(at, &header)
            .is_some_and(|slot| slot.repeats(&units[after]))
            && self.goes_on(view, at + header.frame_bytes, after + 1, most)?;
        let lost = |i: usize| {
            let k = i % units.len();
            Lost {
                header: units[k].header.clone(),
                chanmap: units[k].chanmap,
                place: if k == 0 { Place::First } else { Place::At(k) },
                proved: true,
            }
        };
        Ok(goes_on.then(|| (next..=next + last).map(lost).collect()))
    }

    /// Whether the next sound frame from `at` on, where place `k` comes next,
    /// is that of its place, the frames before it as long as ever; or whether
    /// the stream ends with an access unit. Where another stream has begun
    /// whose frames are as long as those of this one, it is the order of the
    /// substreams that says so. Cores of AC-3 as long as the dependents
    /// between them may be those of a stream of AC-3 alone, so that there a
    /// dependent has to come, within the `most` access units of a damage.
    fn goes_on(&self, view: View<'_>, mut at: usize, k: usize, most: usize) -> Waits<bool> {
        let units = &self.template;
        let core = &units[0].header;
        let alike = core.syntax != Syntax::Eac3 && core.frame_bytes == units[1].header.frame_bytes;
        let within = if alike { most } else { STEADY as usize };
        let places = (k..).map(|k| k % units.len());
        for k in places.take(within * units.len()) {
            if view.over && at == view.data.len() {
                return Ok(k == 0 && !alike);
            }
            if let Some(header) = view.header(at)?
                && view.sound(at, &header)?
            {
                let slot = view.slot(at, &header);
                let there = slot.is_some_and(|slot| slot.is_another(&units[k]));
                if !(there && alike && k == 0) {
                    return Ok(there);
                }
            }
            at += units[k].header.frame_bytes;
        }
        Ok(false)
    }
}

/// The search for frames proved by their bodies.
struct Search<'u, 'v> {
    units: &'u Units,
    view: View<'v>,
    /// What [`Units::ahead`] found.
    ahead: &'u [(FrameHeader, Levels)],
    path: Vec<Lost>,
    /// The first way found, and how many there are, up to two.
    found: Option<Vec<Lost>>,
    ways: usize,
}

impl Search<'_, '_> {
    /// Goes on at `at`, where `next` comes next, behind the frames of `path`.
    fn from(&mut self, at: usize, next: usize) -> Waits<()> {
        let view = self.view;
        if !self.path.is_empty()
            && (view.over && at == view.data.len() || self.units.stands(view, at, next)?)
        {
            self.ways += 1;
            self.found.get_or_insert_with(|| self.path.clone());
            return Ok(());
        }
        if self.path.len() >= IN_A_ROW {
            return Ok(());
        }
        for (place, slot) in self.units.places(next) {
            if slot.header.syntax != Syntax::Eac3 {
                continue;
            }
            for size in self.sizes(at, place, slot)? {
                if self.ways > 1 || view.left.get() == 0 {
                    return Ok(());
                }
                if view
                    .get(at, size)?
                    .is_some_and(|body| slot.proves(view, body, self.ahead))
                {
                    self.path.push(Lost {
                        header: slot.sized(size),
                        chanmap: slot.chanmap,
                        place,
                        proved: true,
                    });
                    self.from(at + size, place.next())?;
                    self.path.pop();
                }
            }
        }
        Ok(())
    }

    /// The sizes a frame of `slot` at `at` may have: that which ends where
    /// the first frame stands by itself, or else with the stream, and those
    /// it has had that are less.
    fn sizes(&self, at: usize, place: Place, slot: &Slot) -> Waits<Vec<usize>> {
        let mut sizes: Vec<usize> = slot.sizes().collect();
        // a frame of the largest size, and the sync word behind it
        let view = self.view;
        let reach = LARGEST + 2;
        view.get(at, reach)?;
        let window = &view.data[at..view.data.len().min(at + reach)];
        let mut most = (view.over && window.len() <= LARGEST).then_some(window.len());
        let mut from = SMALLEST;
        while let Some(size) = find_sync(window, from) {
            from = size + 1;
            if self.units.stands(view, at + size, place.next())? {
                most = Some(size);
                break;
            }
        }
        if let Some(most) = most {
            sizes.retain(|&size| size < most);
            sizes.push(most);
        }
        Ok(sizes)
    }
}

#[cfg(test)]
mod tests {
    use std::ops::Range;

    use crate::eac3::{Split, Splitter};

    use super::*;

    /// What a splitter that conceals makes of a stream: how long each piece
    /// is, and what.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum Told {
        Sound(usize),
        Failing(usize),
        Lost(usize, u8),
        Gap(usize),
    }
    use Told::{Failing, Gap, Sound};

    fn lost(size: usize) -> Told {
        Told::Lost(size, 0)
    }

    /// A sound frame of independent substream `id` of six blocks at 48 kHz.
    /// Its body is noise without a sync word.
    fn frame(size: usize, id: u8, seed: u64) -> Vec<u8> {
        let mut state = seed + 1;
        let mut bytes: Vec<u8> = (0..size)
            .map(|_| {
                state = state.wrapping_mul(0x5851_F42D_4C95_7F2D).wrapping_add(1);
                (state >> 56) as u8 | 0x80
            })
            .collect();
        let words = size / 2 - 1;
        bytes[..6].copy_from_slice(&[
            0x0B,
            0x77,
            id << 3 | (words >> 8) as u8,
            words as u8,
            0x34,
            0x80,
        ]);
        seal(&mut bytes);
        bytes
    }

    /// Makes the checksum of a frame hold.
    fn seal(frame: &mut [u8]) {
        let end = frame.len() - 2;
        frame[end..].fill(0);
        let sum = CRC16.update_bytes(0, &frame[2..]);
        frame[end..].copy_from_slice(&sum.to_be_bytes());
        assert!(crc_ok(frame, &FrameHeader::parse(frame).unwrap()));
    }

    fn steady(frames: usize) -> Vec<Vec<u8>> {
        (0..frames).map(|i| frame(64, 0, i as u64)).collect()
    }

    fn told(stream: &[u8], piece: usize) -> Vec<Told> {
        let mut splitter = Splitter::new(4096).concealing(true);
        let mut told = Vec::new();
        let mut pieces = stream.chunks(piece);
        let mut at = 0;
        loop {
            match splitter.next() {
                Split::Frame { bytes, crc, .. } => {
                    at += bytes.len();
                    told.push(if crc.unwrap() {
                        Sound(bytes.len())
                    } else {
                        Failing(bytes.len())
                    });
                }
                Split::Lost(frame) => {
                    assert_eq!(frame.offset as usize, at);
                    assert_eq!(frame.bytes, &stream[at..at + frame.bytes.len()]);
                    at += frame.bytes.len();
                    told.push(Told::Lost(frame.bytes.len(), frame.header.substream_id));
                }
                Split::Gap { bytes, .. } => {
                    at += bytes as usize;
                    match told.last_mut() {
                        Some(Gap(before)) => *before += bytes as usize,
                        _ => told.push(Gap(bytes as usize)),
                    }
                }
                Split::Wait => match pieces.next() {
                    Some(piece) => splitter.push(piece),
                    None => splitter.finish(),
                },
                Split::End => return told,
            }
        }
    }

    /// What is told of `frames`, the same in pieces of any size.
    #[track_caller]
    fn split(frames: &[Vec<u8>]) -> Vec<Told> {
        let stream = frames.concat();
        let whole = told(&stream, usize::MAX);
        for piece in [1, 7, 63, 1000] {
            assert_eq!(told(&stream, piece), whole, "pieces of {piece}");
        }
        whole
    }

    /// `n` sound frames of 64 bytes, `middle`, and `m` more.
    fn between(n: usize, middle: &[Told], m: usize) -> Vec<Told> {
        [&vec![Sound(64); n][..], middle, &vec![Sound(64); m]].concat()
    }

    /// Without a body to prove it a frame is told by its place, once eight
    /// access units have had the same sizes and no sooner.
    #[test]
    fn a_place_is_proof_after_eight_access_units_of_the_same_sizes() {
        for before in 6..=10 {
            let mut frames = steady(16);
            frames[before].fill(0);
            let what = if before < 8 { Gap(64) } else { lost(64) };
            assert_eq!(split(&frames), between(before, &[what], 15 - before));
        }
        // another size starts the count again
        let mut frames = steady(24);
        frames[9] = frame(80, 0, 1);
        frames[16].fill(0);
        let mut expected = between(16, &[Gap(64)], 7);
        expected[9] = Sound(80);
        assert_eq!(split(&frames), expected);
        frames[16] = frame(64, 0, 16);
        frames[18].fill(0);
        expected[16] = Sound(64);
        expected[18] = lost(64);
        assert_eq!(split(&frames), expected);
    }

    /// Two seconds are 62.5 frames of 32 ms, and a frame damaged in part may
    /// stand at each end.
    #[test]
    fn a_place_is_proof_for_damage_of_two_seconds() {
        for (n, what) in [(64, vec![lost(64); 64]), (65, vec![Gap(65 * 64)])] {
            let mut frames = steady(90);
            frames[10..10 + n].iter_mut().for_each(|f| f.fill(0));
            assert_eq!(split(&frames), between(10, &what, 80 - n));
        }
    }

    /// The frames that belong there have to be as long as the damage, and
    /// the frame behind it the one that comes after them.
    #[test]
    fn a_place_is_no_proof_where_the_sizes_or_the_next_frame_do_not_fit() {
        for length in [1, 2, 63, 65, 66, 127, 130] {
            let mut frames = steady(20);
            frames.insert(12, vec![1; length]);
            assert_eq!(split(&frames), between(12, &[Gap(length)], 8), "{length}");
        }
        // two programmes: the second is missing after the damage
        let units = |n: u64| -> Vec<Vec<u8>> {
            (0..n)
                .flat_map(|i| [frame(64, 0, i), frame(64, 1, i)])
                .collect()
        };
        let mut frames = units(12);
        frames[20].fill(0);
        assert_eq!(split(&frames), between(20, &[lost(64)], 3));
        frames[21] = frame(64, 0, 9);
        assert_eq!(split(&frames), between(20, &[Gap(64)], 3));
        // and the place says which of the two it is
        let mut frames = units(12);
        frames[21].fill(0);
        frames[22].fill(0);
        let middle = [Told::Lost(64, 1), lost(64)];
        assert_eq!(split(&frames), between(21, &middle, 1));
    }

    /// The body proves a frame of any size from the second access unit on,
    /// at the end of the stream too, and whatever became of its header.
    #[test]
    fn a_body_is_proof_of_a_frame_of_any_size() {
        let sizes = [64, 80, 72, 96, 64, 128, 70, 110];
        let frames: Vec<Vec<u8>> = sizes.iter().map(|&s| frame(s, 0, s as u64)).collect();
        for at in 1..sizes.len() {
            for (from, to) in [(0, 2), (2, 4), (0, 6), (0, 8)] {
                // the first frame is known whole by the header after it
                if at == 1 && from == 0 {
                    continue;
                }
                let mut damaged = frames.clone();
                // what is left of the bytes an encoder changes is as before
                damaged[at][5..8].copy_from_slice(&frames[at - 1][5..8]);
                seal(&mut damaged[at]);
                damaged[at][from..to].fill(0xFF);
                let mut expected: Vec<Told> = sizes.iter().map(|&s| Sound(s)).collect();
                expected[at] = lost(sizes[at]);
                assert_eq!(split(&damaged), expected, "frame {at}, {from}..{to}");
            }
        }
        // the levels are as they came where the bytes before them are not
        let mut damaged = frames.clone();
        damaged[4][5] ^= 1;
        seal(&mut damaged[4]);
        damaged[4][2..5].fill(0xFF);
        damaged[5][2..6].fill(0xFF);
        let mut expected: Vec<Told> = sizes.iter().map(|&s| Sound(s)).collect();
        (expected[4], expected[5]) = (lost(64), lost(128));
        assert_eq!(split(&damaged), expected);
        // or as they were a few frames before, or are from there on
        let levels = |levels: [u8; 6]| -> Vec<Vec<u8>> {
            let mut frames = steady(6);
            for (frame, level) in frames.iter_mut().zip(levels) {
                frame[6..8].copy_from_slice(&[0x80, level]);
                seal(frame);
            }
            frames[4][..8].fill(0);
            frames
        };
        for told in [[1, 2, 1, 3, 2, 1], [1, 1, 1, 1, 2, 2]] {
            assert_eq!(split(&levels(told)), between(4, &[lost(64)], 1));
        }
        let once = levels([1, 1, 1, 1, 2, 1]);
        assert_eq!(split(&once), between(4, &[Gap(64)], 1));
        let mut frames = levels([1; 6]);
        // a byte of the body wrong as well, and nothing proves it
        frames[4][40] ^= 1;
        assert_eq!(split(&frames), between(4, &[Gap(64)], 1));
    }

    /// A lost frame that is the first of its access unit says that the one
    /// before it is whole, so that the next can be told by that one.
    #[test]
    fn a_lost_frame_ends_the_access_unit_before_it() {
        let mut frames: Vec<Vec<u8>> = (0..4)
            .flat_map(|i| [frame(64, 0, i), frame(80, 1, i)])
            .collect();
        frames[2][4] = 0xFF;
        frames[4][4] = 0xFF;
        let mut expected = [Sound(64), Sound(80)].repeat(4);
        (expected[2], expected[4]) = (lost(64), lost(64));
        assert_eq!(split(&frames), expected);
    }

    /// Behind bytes that belong to no frame the place is not known, and a
    /// body proves nothing until a sound frame has come.
    #[test]
    fn a_frame_behind_a_gap_is_not_told_by_its_body() {
        let mut frames = steady(12);
        frames[5][4] = 0xFF;
        assert!(FrameHeader::parse(&frames[5]).is_err());
        assert_eq!(split(&frames), between(5, &[lost(64)], 6));
        frames.insert(5, vec![1; 30]);
        assert_eq!(split(&frames), between(5, &[Gap(30 + 64)], 6));
    }

    /// A frame of the first access unit whose checksum fails does not say
    /// that the unit is over, though it is as long as the first of it.
    #[test]
    fn a_failing_frame_does_not_end_the_first_access_unit() {
        let mut frames = steady(6);
        frames[1][40] ^= 1;
        frames[2][4] = 0xFF;
        let middle = [Failing(64), Gap(64)];
        assert_eq!(split(&frames), between(1, &middle, 3));
    }

    /// A size that ends at a sync word is what the frame says it is, unless
    /// the body proves another; one past the end of the stream takes no
    /// sound frame with it.
    #[test]
    fn a_size_too_large_gives_the_frames_inside_back() {
        let mut frames = steady(12);
        frames[5][3] = 63;
        assert_eq!(FrameHeader::parse(&frames[5]).unwrap().frame_bytes, 128);
        assert_eq!(split(&frames), between(5, &[lost(64)], 6));
        // the body damaged too: the frame is taken at its word
        frames[5][40] ^= 1;
        assert_eq!(split(&frames), between(5, &[Failing(128)], 5));
        // past the end, in a stream whose sizes vary
        let mut frames = steady(7);
        frames[2] = frame(80, 0, 2);
        frames[5][2..4].copy_from_slice(&[7, 0xFF]);
        assert_eq!(split(&frames)[5..], [lost(64), Sound(64)]);
        frames[5][40] ^= 1;
        assert_eq!(split(&frames)[5..], [Gap(64), Sound(64)]);
    }

    /// A sound AC-3 frame of 128 bytes, or of 160 if `longer`.
    fn core(longer: bool, seed: u64) -> Vec<u8> {
        let mut bytes = frame(if longer { 160 } else { 128 }, 0, seed);
        bytes[4..7].copy_from_slice(&[if longer { 2 } else { 0 }, 0x40, 0x40]);
        let first = bytes.len() / 8 * 5;
        let holds = (0..=u16::MAX).any(|word| {
            bytes[2..4].copy_from_slice(&word.to_be_bytes());
            CRC16.update_bytes(0, &bytes[2..first]) == 0
        });
        assert!(holds, "a word makes the first checksum hold");
        seal(&mut bytes);
        bytes
    }

    /// A sound frame of 64 bytes of dependent substream `id`.
    fn dependent(id: u8, seed: u64) -> Vec<u8> {
        let mut bytes = frame(64, id, seed);
        bytes[2] |= 0x40;
        bytes[6..8].fill(0);
        seal(&mut bytes);
        bytes
    }

    /// Access units of an AC-3 core and an E-AC-3 dependent.
    fn on_ac3(units: u64) -> Vec<Vec<u8>> {
        (0..units)
            .flat_map(|i| [core(false, i), dependent(0, i)])
            .collect()
    }

    /// What is told of `units` of them, but for `other`.
    fn units_but(units: usize, other: &[(usize, Told)]) -> Vec<Told> {
        let mut told = [Sound(128), Sound(64)].repeat(units);
        for &(at, what) in other {
            told[at] = what;
        }
        told
    }

    /// The one dependent of an AC-3 core is told by its place between two
    /// sound cores, once eight access units have had the same sizes; so in
    /// each of the access units that lose it.
    #[test]
    fn the_dependent_of_an_ac3_core_is_told_by_the_cores_around_it() {
        for before in 6..=10 {
            let mut frames = on_ac3(14);
            frames[2 * before + 1].fill(0);
            let what = if before < 8 { Gap(64) } else { lost(64) };
            assert_eq!(split(&frames), units_but(14, &[(2 * before + 1, what)]));
        }
        let mut frames = on_ac3(16);
        for at in [21, 23, 27] {
            frames[at].fill(0);
        }
        let expected = [21, 23, 27].map(|at| (at, lost(64)));
        assert_eq!(split(&frames), units_but(16, &expected));
    }

    /// Anything else between or around the cores proves nothing, and a core
    /// is never told by its place.
    #[test]
    fn the_dependent_of_an_ac3_core_needs_its_size_and_both_cores() {
        let none = |frames: &[Vec<u8>], case: &str| {
            let told = split(frames);
            let lost = told.iter().any(|t| matches!(t, Told::Lost(..)));
            assert!(!lost, "{case}: {told:?}");
            told
        };
        for length in [1, 62, 63, 65, 66, 128, 192] {
            let mut frames = on_ac3(14);
            frames[21] = vec![0; length];
            let expected = units_but(14, &[(21, Gap(length))]);
            assert_eq!(none(&frames, "another length"), expected, "{length}");
        }
        // as long as one, where none is missing
        let mut frames = on_ac3(14);
        frames.insert(22, vec![0; 64]);
        none(&frames, "bytes behind the dependent");
        // with its sync word left, the core before it is a frame that fails
        let cores = [(20, "the core before"), (22, "the core behind")];
        for ((at, case), left) in cores.into_iter().flat_map(|c| [(c, 0), (c, 2)]) {
            let mut frames = on_ac3(14);
            frames[21][left..].fill(0xFF);
            frames[at][40] ^= 1;
            none(&frames, case);
            frames[at] = core(true, 3);
            none(&frames, case);
            // as long as the core, and of E-AC-3
            frames[at] = frame(128, 0, 3);
            none(&frames, case);
            frames[at].fill(0);
            none(&frames, case);
        }
        let mut frames = on_ac3(14);
        frames[20].fill(0);
        let mut expected = units_but(14, &[]);
        expected[20] = Gap(128);
        assert_eq!(none(&frames, "a core alone"), expected);
        // nothing behind it
        let mut frames = on_ac3(14);
        frames[27].fill(0);
        none(&frames, "the last");
        // two dependents, of which one or both are missing
        let two: Vec<Vec<u8>> = (0..14)
            .flat_map(|i| [core(false, i), dependent(0, i), dependent(1, i)])
            .collect();
        for lost in [&[31][..], &[32], &[31, 32]] {
            let mut frames = two.clone();
            for &at in lost {
                frames[at].fill(0);
            }
            none(&frames, "two dependents");
        }
        let mut frames = two.clone();
        frames[31].fill(0);
        frames.remove(32);
        none(&frames, "two dependents, and one of them left out");
        // another programme on the core's heels is no dependent of it
        let mut frames: Vec<Vec<u8>> = (0..14)
            .flat_map(|i| [core(false, i), frame(64, 1, i)])
            .collect();
        frames[21].fill(0);
        none(&frames, "another programme");
    }

    /// Bytes that are one frame by their checksum and two by theirs are
    /// neither.
    #[test]
    fn two_ways_to_have_the_frames_are_none() {
        let mut frames = vec![frame(64, 0, 0), frame(128, 0, 1), frame(64, 0, 2)];
        let last = frames[2].clone();
        let mut pair = [last.clone(), last.clone()].concat();
        pair[64..66].fill(0);
        let mut one = false;
        for word in 0..=u16::MAX {
            // the header of the second as it came is in the long frame alone
            pair[66..68].copy_from_slice(&word.to_be_bytes());
            let mut long = pair.clone();
            long[3] = 63;
            one = crc_ok(&long, &FrameHeader::parse(&long).unwrap());
            if one {
                break;
            }
        }
        assert!(one, "a word makes the checksum of the long frame hold");
        let mut two = [last.clone(), last].concat();
        for frames in [&mut pair, &mut two] {
            frames[..2].fill(0);
            frames[64..66].fill(0);
        }
        let mut expected = vec![Sound(64), Sound(128), Sound(64), Gap(128), Sound(64)];
        frames.push(pair);
        frames.push(frame(64, 0, 6));
        assert_eq!(split(&frames), expected);
        frames[3] = two;
        expected.splice(3..4, [lost(64), lost(64)]);
        assert_eq!(split(&frames), expected);
    }

    /// The first access unit has nothing before it to be told by.
    #[test]
    fn the_first_access_unit_proves_nothing() {
        let mut frames = steady(12);
        frames[0][40] ^= 1;
        frames[1][..2].fill(0);
        // the frame in front of bytes that are no frame goes with them
        assert_eq!(split(&frames), between(0, &[Gap(128)], 10));
    }

    /// Sync words with no header behind them have their cost too, and are not
    /// looked through any more once the credit is gone.
    #[test]
    fn sync_words_without_a_header_are_no_way_around_the_credit() {
        let mut failing = frame(64, 0, 1);
        failing[40] ^= 1;
        let junk = [0x0B, 0x77, 0xFF, 0xFF].repeat(1 << 14);
        let mut splitter = Splitter::new(4096).concealing(true);
        splitter.push(&steady(12).concat());
        splitter.push(&[failing.repeat(60), junk].concat());
        splitter.push(&steady(12).concat());
        splitter.finish();
        while !matches!(splitter.next(), Split::End) {}
        // all of it, and not much more headers than it is enough for
        assert!(splitter.spent() > 4 << 20, "{}", splitter.spent());
        assert!(UNREADS.get() < 1 << 16, "{}", UNREADS.get());
        // nor in one look, which goes as far as two seconds of frames are long
        let frames = |n: u64| (0..n).flat_map(|i| frame(4096, 0, i)).collect::<Vec<_>>();
        UNREADS.set(0);
        let mut splitter = Splitter::new(4096).concealing(true);
        splitter.push(&frames(12));
        splitter.push(&vec![0; 1 << 15]);
        splitter.push(&[0x0B, 0x77, 0xFF, 0xFF].repeat(1 << 16));
        splitter.push(&frames(12));
        splitter.finish();
        while matches!(splitter.next(), Split::Frame { .. }) {}
        let credit = (4 << 20) / UNREAD;
        assert!(
            (credit / 2..credit + 16).contains(&UNREADS.get()),
            "{}",
            UNREADS.get()
        );
    }

    /// Bytes that say a frame begins at every eighth of them cost a few times
    /// their number, and a frame no sync word follows is not looked for
    /// among them any more.
    #[test]
    fn bytes_made_to_look_like_frames_cost_little() {
        for header in [
            [7, 0xFF, 0x34, 0x80],
            [6, 0xFF, 0x34, 0x80],
            [1, 0xFE, 0x34, 0x80],
        ] {
            let mut splitter = Splitter::new(4096).concealing(true);
            splitter.push(&steady(12).concat());
            let [a, b, c, d] = header;
            splitter.push(&[0x0B, 0x77, a, b, c, d, 0, 0].repeat(1 << 21));
            splitter.finish();
            while !matches!(splitter.next(), Split::End) {}
            assert!(splitter.spent() < 9 << 20, "{}", splitter.spent());
        }
    }

    /// Junk is not kept while it is looked through.
    #[test]
    fn a_long_damage_is_not_held() {
        let mut splitter = Splitter::new(4096).concealing(true);
        splitter.push(&steady(12).concat());
        let junk = vec![0u8; 1 << 20];
        let mut skipped = 0;
        for _ in 0..24 {
            splitter.push(&junk);
            loop {
                match splitter.next() {
                    Split::Gap { bytes, .. } => skipped += bytes,
                    Split::Wait => break,
                    _ => {}
                }
            }
            assert!(
                splitter.held() <= WINDOW + junk.len(),
                "{}",
                splitter.held()
            );
        }
        assert!(skipped > 20 << 20);
    }

    /// Makes the checksum of the first `n` bytes of a frame, all but the
    /// sync word, come to nothing by the last two of them.
    fn nothing_after(frame: &mut [u8], n: usize) {
        frame[n - 2..n].fill(0);
        let sum = CRC16.update_bytes(0, &frame[2..n]);
        frame[n - 2..n].copy_from_slice(&sum.to_be_bytes());
    }

    /// A body proves a frame with bytes of its own: the header put in front
    /// of it proves nothing by itself, whatever its levels are.
    #[test]
    fn a_body_proves_nothing_without_bytes_of_its_own() {
        // the levels are such that the header of a frame of `size` bytes
        // alone has a checksum that holds
        let levelled = |size: usize| -> Vec<Vec<u8>> {
            let mut of_it = frame(64, 0, 0);
            of_it[3] = (size / 2 - 1) as u8;
            nothing_after(&mut of_it, 8);
            let mut frames = steady(6);
            for frame in &mut frames {
                frame[6..8].copy_from_slice(&of_it[6..8]);
                seal(frame);
            }
            frames
        };
        for (size, junk) in [(8, 0xAA), (8, 0), (32, 0), (64, 0)] {
            let mut frames = levelled(size);
            frames.insert(4, vec![junk; size]);
            let told = split(&frames);
            assert_eq!(told, between(4, &[Gap(size)], 2), "{size} of {junk}");
        }
        // no frame is as short as 14 bytes, and one that is longer has more
        // of its own than the header it is given
        for (size, what) in [(10, Gap(10)), (14, Gap(14)), (16, lost(16)), (18, lost(18))] {
            let mut frames = steady(6);
            let mut short = frame(size, 0, 9);
            short[5..8].copy_from_slice(&frames[3][5..8]);
            seal(&mut short);
            short[..2].fill(0);
            frames.insert(4, short);
            assert_eq!(split(&frames), between(4, &[what], 2), "{size}");
        }
    }

    /// Access units of an independent frame of `one` bytes and a dependent of
    /// `other`, which has the channels `map` says.
    fn with_dependent(units: u64, one: usize, other: usize, map: u8) -> Vec<Vec<u8>> {
        let dependent = |seed| {
            let mut bytes = frame(other, 0, seed);
            bytes[2] |= 0x40;
            bytes[6..9].copy_from_slice(&[0x10, map, 0]);
            seal(&mut bytes);
            bytes
        };
        (0..units)
            .flat_map(|i| [frame(one, 0, i), dependent(i)])
            .collect()
    }

    fn alone(frames: u64, size: usize) -> Vec<Vec<u8>> {
        (0..frames).map(|i| frame(size, 0, i)).collect()
    }

    /// Where one stream goes over into another, the frames of the first are
    /// no proof of those of the second, whichever of the two are as long as
    /// each other.
    #[test]
    fn a_place_is_no_proof_where_another_stream_begins() {
        const REARS: u8 = 0x20;
        const WIDES: u8 = 0x02;
        let both = with_dependent;
        let ac3 = |units| (0..units).map(|i| core(false, i)).collect::<Vec<_>>();
        let on_ac3 = || -> Vec<Vec<u8>> {
            let dependents = both(10, 64, 128, REARS).into_iter().skip(1).step_by(2);
            ac3(10)
                .into_iter()
                .zip(dependents)
                .flat_map(|(a, b)| [a, b])
                .collect()
        };
        // where bytes stand between the two, and frames of the second are
        // overwritten, all of them or all but their sync words
        let none =
            |case, before: Vec<Vec<u8>>, behind: Vec<Vec<u8>>, damaged: Range<usize>, junk| {
                for left in [0, 2] {
                    let mut behind = behind.clone();
                    for frame in &mut behind[damaged.clone()] {
                        frame[left..].fill(0xFF);
                    }
                    let told = split(&[before.clone(), vec![vec![0; junk]], behind].concat());
                    let lost = told.iter().any(|t| matches!(t, Told::Lost(..)));
                    assert!(!lost, "{case}: {told:?}");
                }
            };
        let as_long = || both(10, 64, 64, REARS);
        none(
            "a dependent is gone",
            both(10, 96, 64, REARS),
            alone(9, 64),
            1..2,
            0,
        );
        none("and is as long", as_long(), alone(9, 64), 1..2, 0);
        none("three frames", as_long(), alone(9, 64), 1..4, 0);
        none(
            "a dependent is new",
            alone(10, 64),
            both(8, 64, 64, REARS),
            1..2,
            0,
        );
        none(
            "and a unit more",
            alone(10, 64),
            both(8, 64, 64, REARS),
            1..4,
            0,
        );
        none("other channels", as_long(), both(8, 64, 64, WIDES), 0..1, 0);
        none("to the end", as_long(), alone(3, 64), 1..2, 0);
        let programmes = |n: u64| (0..n).flat_map(|i| [frame(64, 0, i), frame(64, 1, i)]);
        let second = programmes(3).skip(1).step_by(2).collect();
        none(
            "a programme is gone",
            programmes(10).collect(),
            second,
            1..2,
            0,
        );
        let mut failing = [vec![frame(64, 0, 1)], alone(6, 128)].concat();
        failing[0][40] ^= 1;
        none("a failing frame", alone(15, 128), failing, 1..2, 0);
        none("half the size", alone(15, 128), alone(12, 64), 1..3, 0);
        none("bytes between", alone(15, 128), alone(12, 64), 0..0, 128);
        none("and longer frames", alone(15, 64), alone(12, 128), 0..0, 64);
        none("the core of AC-3 alone", on_ac3(), ac3(9), 1..2, 0);
        none("AC-3 gives way", on_ac3(), alone(9, 128), 1..2, 0);
        // the last frames of the first stream are told as ever, and where
        // nothing but the size is another behind them too
        let mut frames = [alone(12, 64), alone(6, 128)].concat();
        frames[10].fill(0);
        let mut expected = [vec![Sound(64); 12], vec![Sound(128); 6]].concat();
        expected[10] = lost(64);
        assert_eq!(split(&frames), expected);
        // damage behind a frame that stands alone in it does not matter
        let mut frames = both(14, 96, 64, REARS);
        for at in [18, 20, 23, 25, 27] {
            frames[at].fill(0);
        }
        let mut expected = [Sound(96), Sound(64)].repeat(14);
        for at in [18, 20, 23, 25] {
            expected[at] = lost(if at % 2 == 0 { 96 } else { 64 });
        }
        expected[27] = Gap(64);
        assert_eq!(split(&frames), expected);
    }

    /// An access unit whose first programme is gone is no unit that begins
    /// with the second.
    #[test]
    fn a_gap_in_place_of_a_programme_begins_no_unit_with_the_next() {
        let units = || -> Vec<Vec<u8>> {
            (0..7)
                .flat_map(|i| [frame(64, 0, i), frame(80, 1, i)])
                .collect()
        };
        for (at, what) in [(8, lost(64)), (9, Told::Lost(80, 1))] {
            let mut frames = units();
            frames[6] = vec![1; 30];
            frames[at][0] = 0;
            let mut expected = [Sound(64), Sound(80)].repeat(7);
            (expected[6], expected[at]) = (Gap(30), what);
            assert_eq!(split(&frames), expected, "{at}");
        }
        // the first programme over, the second goes on by itself
        let mut frames = units();
        for at in [12, 10, 8, 6] {
            frames.remove(at);
        }
        frames.insert(6, vec![1; 30]);
        frames[9][0] = 0;
        let mut expected = [Sound(64), Sound(80)].repeat(3);
        expected.extend([Gap(30), Sound(80), Sound(80), Told::Lost(80, 1), Sound(80)]);
        assert_eq!(split(&frames), expected);
    }

    /// A damaged size that the substream has had is no better than another.
    #[test]
    fn a_size_seen_before_takes_no_sound_frame_with_it() {
        let sizes = [64, 128, 64, 64, 64, 64];
        let mut frames: Vec<Vec<u8>> = sizes.iter().map(|&s| frame(s, 0, 1)).collect();
        frames[3][3] = 63;
        let mut expected = sizes.map(Sound);
        expected[3] = lost(64);
        assert_eq!(split(&frames), expected);
    }

    /// A frame whose checksum fails has its place by any size the substream
    /// has had, whatever substream it says it is of.
    #[test]
    fn a_failing_frame_has_its_place_by_any_size_of_it() {
        let mut frames: Vec<Vec<u8>> = (0..14).map(|i| frame(64 + i % 2 * 2, 0, 1)).collect();
        let mut expected: Vec<Told> = (0..14).map(|i| Sound(64 + i % 2 * 2)).collect();
        frames[10][2] |= 1 << 3;
        frames[11][2] |= 0xC0;
        (expected[10], expected[11]) = (Failing(64), lost(66));
        assert_eq!(split(&frames), expected);
    }

    /// A header as long as its frame that says a substream of another place,
    /// another type or AC-3 does not move a frame its body proves.
    #[test]
    fn a_failing_frame_is_that_of_the_place_its_body_proves() {
        // two programmes, and the header of either says the other
        for (at, id) in [(10, 0), (11, 1)] {
            let mut frames: Vec<_> = (0..20).map(|i| frame(64, i as u8 % 2, i)).collect();
            frames[at][2] ^= 1 << 3;
            assert_eq!(
                split(&frames),
                between(at, &[Told::Lost(64, id)], 19 - at),
                "{at}"
            );
            // whichever version of the syntax it says
            frames[at][5] = 12 << 3;
            assert_eq!(
                split(&frames),
                between(at, &[Told::Lost(64, id)], 19 - at),
                "{at}"
            );
        }
        // a core that says it is a dependent has its place by the decoder, as
        // one of another programme than there are, but not with another format
        let mut frames = steady(20);
        frames[10][2] |= 1 << 6;
        assert_eq!(split(&frames), between(10, &[Failing(64)], 9));
        frames[10][4] ^= 1 << 1;
        assert_eq!(split(&frames), between(10, &[lost(64)], 9));
        // and one that reads as AC-3 of 128 bytes
        let mut frames: Vec<_> = (0..20).map(|i| frame(128, 0, i)).collect();
        frames[10][4..6].copy_from_slice(&[0x00, 0x40]);
        let header = FrameHeader::parse(&frames[10]).unwrap();
        assert_eq!((header.syntax, header.frame_bytes), (Syntax::Ac3, 128));
        let mut expected = vec![Sound(128); 20];
        expected[10] = lost(128);
        assert_eq!(split(&frames), expected);
        // with its body damaged too it is told by its place, and the failing
        // frame after it by its header
        frames[10][100] ^= 1;
        frames[11][100] ^= 1;
        expected[11] = Failing(128);
        assert_eq!(split(&frames), expected);
        // before eight access units too, where no frame is of AC-3
        assert_eq!(split(&frames[3..]), expected[3..]);
        // but one as long as no frame has been has no place
        frames[10].resize(160, 1);
        frames[10][4] = 0x02;
        let header = FrameHeader::parse(&frames[10]).unwrap();
        assert_eq!((header.syntax, header.frame_bytes), (Syntax::Ac3, 160));
        expected[10] = Gap(160);
        assert_eq!(split(&frames), expected);
        // nor have two of them
        frames[11] = frames[10].clone();
        expected[10] = Gap(320);
        expected.remove(11);
        assert_eq!(split(&frames), expected);
    }

    /// A failing frame of AC-3 is the first of it where a sound one follows,
    /// whatever is between them, and where nothing does.
    #[test]
    fn a_failing_frame_of_ac3_may_be_where_the_stream_changes() {
        let mut first = core(true, 0);
        first[100] ^= 1;
        let mut unread = core(true, 1);
        unread[5] |= 0xF8;
        let mut frames = steady(12);
        frames.push(first);
        let mut expected = vec![Sound(64); 12];
        expected.push(Failing(160));
        assert_eq!(split(&frames), expected);
        let sound = (2..10).map(|i| core(true, i));
        frames.extend(sound.clone());
        expected.extend([Sound(160); 8]);
        assert_eq!(split(&frames), expected);
        frames.insert(13, unread);
        expected.insert(13, Gap(160));
        assert_eq!(split(&frames), expected);
        // with the second cut off
        frames.truncate(13);
        frames.push(core(true, 1)[..100].to_vec());
        let told = told(&frames.concat(), usize::MAX);
        assert_eq!(told[..13], expected[..13]);
    }

    /// Frames that have a place for their size alone prove nothing, so that
    /// no more checksums are computed for them than for any other damage.
    #[test]
    fn a_frame_of_ac3_with_a_place_gives_no_credit() {
        let mut foreign = frame(512, 0, 1);
        foreign[4..6].copy_from_slice(&[0x10, 0x40]);
        foreign[100] ^= 1;
        let header = FrameHeader::parse(&foreign).unwrap();
        assert_eq!((header.syntax, header.frame_bytes), (Syntax::Ac3, 512));
        let mut failing = frame(512, 0, 2);
        failing[100] ^= 1;
        let mut splitter = Splitter::new(4096).concealing(true);
        splitter.push(&[frame(512, 0, 0), frame(512, 0, 3)].concat());
        splitter.push(&[foreign, failing].concat().repeat(1 << 13));
        splitter.finish();
        // but none is left out where the credit ends
        let mut lost = 0;
        loop {
            match splitter.next() {
                Split::Lost(_) => lost += 1,
                Split::End => break,
                Split::Gap { .. } => panic!("a frame is left out"),
                _ => {}
            }
        }
        assert!(lost > 100, "{lost}");
        assert!(splitter.spent() < 9 << 20, "{}", splitter.spent());
    }

    /// Beside a programme of AC-3 a header of another syntax is wrong as well.
    #[test]
    fn a_frame_beside_ac3_that_reads_as_ac3_has_the_place_its_body_proves() {
        let mut frames: Vec<_> = (0..12)
            .flat_map(|i| [core(false, i), frame(192, 1, i)])
            .collect();
        frames[21][4..6].copy_from_slice(&[0x04, 0x40]);
        let header = FrameHeader::parse(&frames[21]).unwrap();
        assert_eq!((header.syntax, header.frame_bytes), (Syntax::Ac3, 192));
        let mut expected = [Sound(128), Sound(192)].repeat(12);
        expected[21] = Told::Lost(192, 1);
        assert_eq!(split(&frames), expected);
    }

    /// Without its body a header that says the other of two programmes is
    /// believed until their sizes have been steady, and where another stream
    /// begins.
    #[test]
    fn a_failing_frame_without_a_body_is_moved_by_its_place_alone() {
        let units = |n: u64| -> Vec<_> { (0..n).map(|i| frame(64, i as u8 % 2, i)).collect() };
        let damaged = |mut frames: Vec<Vec<u8>>, at: usize| {
            frames[at][2] ^= 1 << 3;
            frames[at][40] ^= 1;
            frames
        };
        let steady = split(&damaged(units(24), 20));
        assert_eq!(steady, between(20, &[lost(64)], 3));
        let second = split(&damaged(units(24), 21));
        assert_eq!(second, between(21, &[Told::Lost(64, 1)], 2));
        assert_eq!(
            split(&damaged(units(24), 8)),
            between(8, &[Failing(64)], 15)
        );
        let mut other = damaged(units(24), 20);
        other[21] = frame(64, 0, 1);
        assert_eq!(split(&other), between(20, &[Failing(64)], 3));
        // nor where the other programme ends at the damage, though another
        // failing frame stands where its next one would
        let mut ends: Vec<_> = units(20);
        ends.extend((20..32).map(|i| frame(64, 0, i)));
        for at in [21, 23] {
            ends[at][40] ^= 1;
        }
        let mut expected = vec![Sound(64); 32];
        (expected[21], expected[23]) = (Failing(64), Failing(64));
        assert_eq!(split(&ends), expected);
        // or the stream soon after it
        let mut ends: Vec<_> = units(20);
        ends.extend([frame(64, 1, 20), frame(64, 1, 21)]);
        ends[20][40] ^= 1;
        assert_eq!(split(&ends), between(20, &[Failing(64)], 1));
        // or where dependents of another format begin
        let mut begin: Vec<_> = (0..12).map(|i| frame(64, 0, i)).collect();
        for i in 0..8 {
            let mut other = dependent(0, i);
            other[4] ^= 1 << 1;
            seal(&mut other);
            begin.extend([other, frame(64, 0, i)]);
        }
        for at in [12, 14] {
            begin[at][40] ^= 1;
        }
        let mut expected = vec![Sound(64); 28];
        (expected[12], expected[14]) = (Failing(64), Failing(64));
        assert_eq!(split(&begin), expected);
        // though the sizes change with them
        begin[14] = frame(66, 0, 1);
        expected[14] = Sound(66);
        assert_eq!(split(&begin), expected);
    }

    /// The levels of two dependents alike but for their programmes are both
    /// looked for behind the damage.
    #[test]
    fn the_levels_ahead_are_those_of_every_programme() {
        let mut frames: Vec<Vec<u8>> = (0..6)
            .flat_map(|i| {
                let level = |mut bytes: Vec<u8>, level: u8| {
                    bytes[5] = 0x80 | level;
                    seal(&mut bytes);
                    bytes
                };
                let changed = if i < 3 { 2 } else { 5 };
                [
                    frame(80, 0, i),
                    level(dependent(0, i), 1),
                    frame(80, 1, i),
                    level(dependent(0, i), changed),
                ]
            })
            .collect();
        frames[15][..8].fill(0);
        let mut expected = [Sound(80), Sound(64)].repeat(12);
        expected[15] = lost(64);
        assert_eq!(split(&frames), expected);
    }

    /// The sizes and levels of a place are those of the format it has.
    #[test]
    fn a_place_forgets_the_sizes_of_another_format() {
        let sizes = |other: u8| {
            let mut units = Units::default();
            for (size, byte) in [(128, other), (64, 0x34), (66, 0x34), (66, 0x34)] {
                let mut bytes = frame(size, 0, 1);
                bytes[4] = byte;
                seal(&mut bytes);
                units.sound(&bytes, &FrameHeader::parse(&bytes).unwrap());
            }
            units.template[0].sizes().collect::<Vec<_>>()
        };
        assert_eq!(sizes(0x34), [66, 64, 128]);
        assert_eq!(sizes(0x3E), [66, 64]);
    }

    /// A sync word in front of zeros reads as a frame of AC-3 of 128 bytes
    /// whose checksums hold. It is none, and no frame is a header in front of
    /// one value, unless a sync word follows it, as ever.
    #[test]
    fn a_fill_is_no_body() {
        let zeros = |n: usize| [vec![0x0B, 0x77], vec![0; n - 2]].concat();
        let steady = |n: u64| (0..n).map(|i| frame(256, 0, i)).collect::<Vec<_>>();
        let around = |middle: Told| {
            let mut told = vec![Sound(256); 12];
            told.insert(10, middle);
            told
        };
        let mut frames = steady(13);
        frames[10] = zeros(256);
        assert_eq!(split(&frames), around(lost(256)));
        // nor does it end the damage before it
        let mut frames = steady(14);
        frames[10].fill(0xFF);
        frames[11] = zeros(256);
        let mut expected = around(lost(256));
        expected.insert(10, lost(256));
        assert_eq!(split(&frames), expected);
        for n in [130, 200, 254] {
            let mut frames = steady(12);
            frames.insert(10, zeros(n));
            assert_eq!(split(&frames), around(Gap(n)), "{n}");
        }
        let mut frames = steady(12);
        frames.insert(10, zeros(200).repeat(300));
        assert_eq!(split(&frames), around(Gap(60_000)));
        let mut frames = steady(12);
        frames.insert(10, zeros(128));
        assert_eq!(split(&frames), around(Sound(128)));
        // a header of E-AC-3 in front of another value
        for value in [0xFF, 0x55, 0] {
            let mut filled = frame(256, 0, 0);
            filled[LEAD..].fill(value);
            let holds = (0..=u16::MAX).any(|word| {
                filled[6..LEAD].copy_from_slice(&word.to_be_bytes());
                CRC16.update_bytes(0, &filled[2..]) == 0
            });
            assert!(holds, "a word makes the checksum hold");
            filled.push(value);
            let mut frames = steady(12);
            frames.insert(10, filled);
            assert_eq!(split(&frames), around(Gap(257)), "{value}");
        }
    }

    /// Whether a sync word follows a frame is told from the bytes there, and
    /// not from where a read of them ends.
    #[test]
    fn what_follows_a_frame_does_not_go_by_where_a_read_ends() {
        let mut frames: Vec<Vec<u8>> = (0..12).map(|i| frame(4096, 0, i)).collect();
        for at in [4, 8] {
            frames.insert(at, vec![1; 3]);
        }
        frames[8].drain(..3);
        let stream = frames.concat();
        // a read ends with the fourth frame, or a byte behind it
        for read_bytes in [4096, 4097, 8192, 4 * 4096, 4 * 4096 + 1, 1 << 20] {
            let mut splitter = Splitter::new(read_bytes).concealing(true);
            splitter.push(&stream);
            splitter.finish();
            let mut alone = Vec::new();
            loop {
                match splitter.next() {
                    Split::Frame {
                        offset,
                        followed: false,
                        ..
                    } => alone.push(offset),
                    Split::End => break,
                    _ => {}
                }
            }
            assert_eq!(alone, [3 * 4096], "reads of {read_bytes}");
        }
    }

    /// Cores of AC-3 as long as the dependents between them say nothing of
    /// whether one is missing: a core is not taken for a dependent where
    /// AC-3 alone goes on, whichever of its frames are damaged.
    #[test]
    fn a_core_of_ac3_as_long_as_its_dependent_is_not_told_by_its_place() {
        let on_ac3 = |units: u64| -> Vec<Vec<u8>> {
            let dependents = with_dependent(units, 64, 128, 0x20);
            let dependents = dependents.into_iter().skip(1).step_by(2);
            let cores = (0..units).map(|i| core(false, i));
            cores.zip(dependents).flat_map(|(a, b)| [a, b]).collect()
        };
        let ac3 = |n: u64| (0..n).map(|i| core(false, i)).collect::<Vec<_>>();
        for (cores, damaged) in [
            (10, &[1][..]),
            (10, &[1, 3]),
            (10, &[1, 3, 5, 7]),
            (4, &[1, 3]),
            (5, &[1, 3]),
            (80, &[1, 3, 5, 7, 9, 11, 13, 15, 17, 19]),
        ] {
            let mut behind = ac3(cores);
            for &at in damaged {
                behind[at].fill(0xFF);
            }
            let told = split(&[on_ac3(10), behind].concat());
            let lost = told.iter().any(|t| matches!(t, Told::Lost(..)));
            assert!(!lost, "{cores}, {damaged:?}: {told:?}");
        }
        // where the dependents go on they are told, however many are gone
        for damaged in [
            &[21][..],
            &[21, 23],
            &(21..45).step_by(2).collect::<Vec<_>>(),
        ] {
            let mut frames = on_ac3(30);
            let mut expected = vec![Sound(128); 60];
            for &at in damaged {
                frames[at].fill(0xFF);
                expected[at] = lost(128);
            }
            assert_eq!(split(&frames), expected, "{damaged:?}");
        }
    }

    /// Bytes in front of the last frame are no frame that has it inside,
    /// though their checksum says so.
    #[test]
    fn the_last_sound_frame_is_not_taken_into_a_lost_one() {
        for seen in [false, true] {
            let mut frames = steady(6);
            if seen {
                frames[2] = frame(164, 0, 2);
            }
            let last = frame(64, 0, 9);
            let mut long = [vec![1; 100], last.clone()].concat();
            long[..LEAD].copy_from_slice(&frames[5][..LEAD]);
            long[3] = 164 / 2 - 1;
            let holds = (0..=u16::MAX).any(|word| {
                long[50..52].copy_from_slice(&word.to_be_bytes());
                CRC16.update_bytes(0, &long[2..]) == 0
            });
            assert!(holds, "a word makes the checksum hold");
            long[..2].fill(0);
            assert!(long.ends_with(&last));
            frames.push(long);
            let mut expected = between(6, &[Gap(100)], 1);
            if seen {
                expected[2] = Sound(164);
            }
            assert_eq!(split(&frames), expected, "a size seen before: {seen}");
        }
    }
}

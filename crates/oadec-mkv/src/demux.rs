//! The head of a file: the EBML header, and the elements of the `Segment`
//! up to its tracks.

use std::io::{Read, Seek};

use crate::ebml::{Element, Home, home, id};
use crate::error::{Error, Fault};
use crate::input::{Header, Input};
use crate::limits;
use crate::reader::TrackReader;
use crate::tracks::{Track, TrackKey, tracks};

/// The `TimestampScale` of a file that states none: a tick is a millisecond.
const DEFAULT_SCALE: u64 = 1_000_000;

/// A Matroska file whose tracks are known and none of which is read yet.
#[derive(Debug)]
pub struct Demux<R> {
    input: Input<R>,
    /// Where the `Segment` ends; `None` when its size is unknown.
    segment_end: Option<u64>,
    tracks: Vec<Track>,
    timestamp_scale: Option<u64>,
}

impl<R: Read + Seek> Demux<R> {
    /// Opens an input that can seek, from where it stands. What is not read
    /// is seeked over, and `Tracks` may be anywhere in the file as long as a
    /// `SeekHead` before the first cluster leads to it.
    ///
    /// # Errors
    ///
    /// When the input is not a Matroska file, ends or breaks before its
    /// tracks are known, or fails.
    pub fn probe_seekable(input: R) -> Result<Self, Error> {
        Self::open(Input::seeking(input)?)
    }
}

impl<R: Read> Demux<R> {
    /// Opens an input that is read forward and never seeked: a pipe.
    ///
    /// # Errors
    ///
    /// As [`Self::probe_seekable`], and when the tracks come after the media
    /// data.
    pub fn probe(input: R) -> Result<Self, Error> {
        Self::open(Input::forward(input))
    }

    /// Every track of the file, those that cannot be read among them.
    #[must_use]
    pub fn tracks(&self) -> &[Track] {
        &self.tracks
    }

    /// The nanoseconds of a tick of the file's clock. `None` when `Info`,
    /// which states them, was not found before the first cluster or by way
    /// of a `SeekHead`: timestamps are then read as milliseconds, which is
    /// the default of the format and not known to be right.
    #[must_use]
    pub fn timestamp_scale_ns(&self) -> Option<u64> {
        self.timestamp_scale
    }

    /// The bytes of the track `key` names, as one stream.
    ///
    /// # Errors
    ///
    /// When there is no such track, or it is one that cannot be read.
    pub fn select(self, key: TrackKey) -> Result<TrackReader<R>, Error> {
        let track = self
            .tracks
            .iter()
            .find(|track| track.key() == key)
            .ok_or(Error::NoSuchTrack(key))?;
        if let Some(why) = track.unsupported {
            return Err(Error::Unsupported {
                track: key.number,
                why,
            });
        }
        let track = track.clone();
        let numbers = self.tracks.iter().map(|track| track.number).collect();
        Ok(TrackReader::new(
            self.input,
            self.segment_end,
            self.timestamp_scale.unwrap_or(DEFAULT_SCALE),
            track,
            numbers,
        ))
    }

    fn open(mut input: Input<R>) -> Result<Self, Error> {
        if input.peek(4)? != crate::SIGNATURE {
            return Err(Error::NotMatroska);
        }
        let mut budget = limits::METADATA;
        let header = next(&mut input, None)?;
        let data = input.load(&header, &mut budget)?;
        ebml_header(&Element::new(header.id, header.at, header.data, &data))?;
        let segment = loop {
            let header = next(&mut input, None)?;
            match home(header.id) {
                _ if header.id == id::SEGMENT => break header,
                Some(Home::Anywhere) => input.skip_to(header.known_end()?)?,
                _ => return Err(Error::damaged(header.at, Fault::Misplaced)),
            }
        };
        input.enter(&segment);
        let mut head = Head {
            segment,
            budget,
            tracks: None,
            timestamp_scale: None,
            places: Vec::new(),
        };
        head.read(&mut input)?;
        Ok(Self {
            input,
            segment_end: segment.end,
            tracks: head
                .tracks
                .ok_or(Error::damaged(segment.at, Fault::NoTracks))?,
            timestamp_scale: head.timestamp_scale,
        })
    }
}

/// The next element header, where the file cannot end yet.
fn next<R: Read>(input: &mut Input<R>, parent: Option<u64>) -> Result<Header, Error> {
    input.header(parent)?.ok_or(Error::Cut {
        offset: input.offset(),
    })
}

/// Whether the file is for a reader of RFC 9559 (sections 3 and 4).
fn ebml_header(element: &Element<'_>) -> Result<(), Error> {
    let mut doc_type = String::new();
    for child in element.children(Home::Ebml) {
        let child = child?;
        child.once()?;
        let fits = match child.id {
            id::READ_VERSION => child.uint()?.unwrap_or(1) == 1,
            id::MAX_ID_LENGTH => child.uint()?.unwrap_or(4) == 4,
            id::MAX_SIZE_LENGTH => (1..=8).contains(&child.uint()?.unwrap_or(8)),
            id::DOC_TYPE_READ_VERSION => child.uint()?.unwrap_or(1) <= 4,
            id::DOC_TYPE => {
                doc_type = child.string();
                true
            }
            _ => true,
        };
        if !fits {
            return Err(Error::damaged(child.at, Fault::Header));
        }
    }
    // WebM is a profile of Matroska; none of the codecs is in it, and its
    // tracks are listed as what they are
    if doc_type != "matroska" && doc_type != "webm" {
        return Err(Error::damaged(element.at, Fault::Header));
    }
    Ok(())
}

/// A place a `SeekHead` names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Place {
    at: u64,
    /// How many `SeekHead`s led to it.
    level: u8,
}

/// What is looked for before the first cluster.
struct Head {
    segment: Header,
    budget: u64,
    tracks: Option<Vec<Track>>,
    timestamp_scale: Option<u64>,
    /// Never more than [`limits::SEEKS`], and no place twice.
    places: Vec<Place>,
}

impl Head {
    /// Reads up to `Tracks` and `Info`, or to the first cluster when they
    /// are not before it, and leaves the input where the clusters are still
    /// to come.
    fn read<R: Read>(&mut self, input: &mut Input<R>) -> Result<(), Error> {
        let end = self.segment.end;
        let mut clusters = false;
        while self.tracks.is_none() || self.timestamp_scale.is_none() {
            if end == Some(input.offset()) {
                break;
            }
            let header = match input.header(end)? {
                Some(header) => header,
                // that the file ends here is for the reader of a track to say
                None if self.tracks.is_some() => break,
                None => {
                    return Err(Error::Cut {
                        offset: input.offset(),
                    });
                }
            };
            match home(header.id) {
                _ if header.id == id::CLUSTER => {
                    clusters = true;
                    break;
                }
                // the next file
                Some(Home::Root) if end.is_none() => break,
                Some(Home::Segment | Home::Anywhere) | None => {}
                Some(_) => return Err(Error::damaged(header.at, Fault::Misplaced)),
            }
            if !self.element(input, &header, 1)? {
                input.skip_to(header.known_end()?)?;
            }
        }
        if self.tracks.is_some() && self.timestamp_scale.is_some() {
            return Ok(());
        }
        if input.seekable() {
            let back = input.offset();
            self.follow(input)?;
            input.jump(back)
        } else if self.tracks.is_none() && clusters {
            Err(Error::TracksAfterClusters)
        } else {
            Ok(())
        }
    }

    /// Reads the element if it is one that is wanted; whether it was.
    fn element<R: Read>(
        &mut self,
        input: &mut Input<R>,
        header: &Header,
        level: u8,
    ) -> Result<bool, Error> {
        match header.id {
            id::TRACKS if self.tracks.is_none() => {
                let data = input.load(header, &mut self.budget)?;
                let element = Element::new(header.id, header.at, header.data, &data);
                self.tracks = Some(tracks(&element)?);
            }
            id::INFO if self.timestamp_scale.is_none() => {
                let data = input.load(header, &mut self.budget)?;
                let element = Element::new(header.id, header.at, header.data, &data);
                let mut scale = DEFAULT_SCALE;
                for child in element.children(Home::Info) {
                    let child = child?;
                    child.once()?;
                    if child.id == id::TIMESTAMP_SCALE {
                        scale = child.uint()?.unwrap_or(DEFAULT_SCALE);
                        if scale == 0 {
                            return Err(Error::damaged(child.at, Fault::TimestampScale));
                        }
                    }
                }
                self.timestamp_scale = Some(scale);
            }
            id::SEEK_HEAD
                if input.seekable()
                    && self.places.len() < limits::SEEKS
                    && header.known_end()? - header.data <= limits::SEEK_HEAD =>
            {
                let data = input.load(header, &mut { limits::SEEK_HEAD })?;
                let element = Element::new(header.id, header.at, header.data, &data);
                // It is advice. Where it breaks off it has no more to give,
                // and what the file is does not hang on it.
                self.seek_head(&element, level).ok();
            }
            _ => return Ok(false),
        }
        Ok(true)
    }

    /// Keeps the places a `SeekHead` names that may have to be visited.
    fn seek_head(&mut self, element: &Element<'_>, level: u8) -> Result<(), Error> {
        for seek in element.children(Home::SeekHead) {
            let seek = seek?;
            if seek.id != id::SEEK {
                continue;
            }
            let (mut target, mut position) = (0, None);
            for child in seek.children(Home::Seek) {
                let child = child?;
                match child.id {
                    // an id is four bytes at most, and a longer one no id
                    id::SEEK_ID if child.data.len() <= 4 => {
                        target = child.uint()?.unwrap_or(0) as u32;
                    }
                    id::SEEK_POSITION => position = child.uint()?,
                    _ => {}
                }
            }
            let wanted = match target {
                id::TRACKS | id::INFO => true,
                id::SEEK_HEAD => level < limits::SEEK_LEVELS,
                _ => false,
            };
            // relative to the first byte in the Segment (section 16)
            let at = position.and_then(|p| self.segment.data.checked_add(p));
            if let (true, Some(at)) = (wanted, at)
                && self.places.len() < limits::SEEKS
                && self.places.iter().all(|place| place.at != at)
            {
                self.places.push(Place { at, level });
            }
        }
        Ok(())
    }

    /// Visits the places until the tracks and the timestamp scale are known.
    /// What is there counts, and not what was promised. The head was read up to
    /// where the input is: in a `Segment` of unknown size all that begins before
    /// that is known.
    fn follow<R: Read>(&mut self, input: &mut Input<R>) -> Result<(), Error> {
        let back = input.offset();
        let (mut next, mut own) = (0, back);
        while let Some(&place) = self.places.get(next)
            && (self.tracks.is_none() || self.timestamp_scale.is_none())
        {
            next += 1;
            if place.at < own {
                own = back;
            }
            if !input.holds(place.at) || !self.has(input, &mut own, place.at)? {
                continue;
            }
            input.jump(place.at)?;
            let header = match input.header(self.segment.end) {
                Ok(Some(header)) => header,
                Err(error @ Error::Io { .. }) => return Err(error),
                _ => continue,
            };
            let budget = self.budget;
            match self.element(input, &header, place.level + 1) {
                // The file can be read without anything but its tracks. Where
                // it is cut is found again by whoever reads a track that far.
                Err(Error::Damaged { .. } | Error::Cut { .. }) if header.id != id::TRACKS => {
                    self.budget = budget;
                }
                done => _ = done?,
            }
        }
        Ok(())
    }

    /// Whether the place `at` is one of the `Segment`. One of unknown size goes
    /// on up to the next file, so the elements are gone over from `own`, where
    /// one of them begins, and one has to begin at `at` too: what is inside
    /// another is not looked for, and where one is damaged or longer than the
    /// file it is not known how far the `Segment` goes.
    fn has<R: Read>(&self, input: &mut Input<R>, own: &mut u64, at: u64) -> Result<bool, Error> {
        if let Some(end) = self.segment.end {
            return Ok(at < end);
        }
        if at < *own {
            return Ok(false);
        }
        input.jump(*own)?;
        loop {
            let header = match input.header(None) {
                Ok(Some(header)) if home(header.id) != Some(Home::Root) => header,
                Err(error @ Error::Io { .. }) => return Err(error),
                _ => return Ok(false),
            };
            match header.end {
                _ if header.at == at => return Ok(true),
                Some(end) if end <= at => input.skip_to(end)?,
                // what is in it is gone over as well
                None if header.id == id::CLUSTER => input.enter(&header),
                _ => return Ok(false),
            }
            *own = input.offset();
        }
    }
}

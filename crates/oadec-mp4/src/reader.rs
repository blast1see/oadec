//! The bytes of one track.

use std::io::{self, Read};

use crate::error::{Error, Fault};
use crate::fragments::{Defaults, Fragment, Of};
use crate::frames;
use crate::input::{Header, Input};
use crate::limits;
use crate::tables::{MovieSamples, Sample, Tables};
use crate::timing::{Clock, Mark, Timing};
use crate::tracks::{Codec, Track};

/// How a track ended.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub enum Ending {
    /// Where the file ends it: behind its last sample, and, where the file
    /// has fragments, at the end of the input between two boxes.
    Clean,
    /// Before that, for this reason.
    Stopped(Error),
}

/// What has been read of a track.
#[derive(Debug, Clone, Default)]
#[non_exhaustive]
pub struct Summary {
    /// The bytes given out.
    pub bytes: u64,
    /// The whole samples among them. The one an input is cut in is not one.
    pub samples: u64,
    /// The fragments that had samples of the track.
    pub fragments: u64,
    /// The errors that were passed on and read past: samples that are not
    /// what their size says. Their bytes are all given out.
    pub damages: u64,
    /// Boxes in no other box whose type is not one a file has there. They
    /// are passed over, as the format wants it; one can also be a fragment
    /// whose type was damaged.
    pub unknown_boxes: u64,
    /// What is wrong with the file behind the last sample of a track whose
    /// tables say that it is whole.
    pub tail: Option<Error>,
}

/// What a track is read from.
pub(crate) struct Start {
    pub track: Track,
    pub tables: Tables,
    pub fragmented: bool,
    pub defaults: Vec<Defaults>,
    pub movie_at: u64,
}

/// The bytes of one track, one sample after another.
///
/// [`Read::read`] gives 0 only at the end of the track, and an error only
/// when it has no byte to give: an error met behind some bytes is the answer
/// of the next call. [`Error::of`] has the [`Error`] behind an
/// [`io::Error`]. After one that [`resumes`](Error::Damaged::resumes) the
/// next read goes on, and no byte was lost; any other is given again to
/// every further read.
#[derive(Debug)]
pub struct TrackReader<R> {
    input: Input<R>,
    track: Track,
    /// The samples of `moov`, until they are read.
    movie: Option<MovieSamples>,
    fragmented: bool,
    fragment: Fragment,
    of: Of,
    movie_at: u64,
    /// The media data the input stands in: where they end, unless they go on
    /// to the end of the input.
    media: Option<Option<u64>>,
    /// Where the last sample ended.
    reached: u64,
    /// The time of the next sample of a fragment that states none.
    time: Option<u64>,
    /// Bytes of the sample that are still to be read, and of the frame in it.
    left: u64,
    frame: u64,
    /// Where the sample is.
    sample: u64,
    pending: Option<Error>,
    ending: Option<Ending>,
    summary: Summary,
    clock: Clock,
}

impl<R> TrackReader<R> {
    /// The track that is read.
    #[must_use]
    pub fn track(&self) -> &Track {
        &self.track
    }

    /// How the track ended; `None` while it goes on. An end is known here as
    /// soon as it is met, which is before the read that says so. A clean one
    /// does not say that nothing was damaged on the way:
    /// [`Summary::damages`] does.
    #[must_use]
    pub fn ending(&self) -> Option<&Ending> {
        self.ending.as_ref()
    }

    /// What has been read so far.
    #[must_use]
    pub fn summary(&self) -> &Summary {
        &self.summary
    }

    /// How far into the input the track has been read, what was passed over
    /// included: a place in the file, where [`Summary::bytes`] is one in the
    /// track. It never goes back, and is at the end of the file or before it.
    #[must_use]
    pub fn input_offset(&self) -> u64 {
        self.input.offset()
    }

    /// What the times of the samples say so far.
    #[must_use]
    pub fn timing(&self) -> &Timing {
        &self.clock.timing
    }

    /// The times of the chunks and of the track runs that were begun since
    /// this was last asked for, in the order of the track. No more than
    /// [`limits::MARKS`] wait to be taken; [`Self::marks_lost`] counts the
    /// others.
    pub fn take_marks(&mut self) -> impl Iterator<Item = Mark> + '_ {
        self.clock.marks.drain(..)
    }

    /// The marks that were not taken in time, and are not given.
    #[must_use]
    pub fn marks_lost(&self) -> u64 {
        self.clock.lost
    }
}

impl<R: Read> TrackReader<R> {
    pub(crate) fn new(mut input: Input<R>, start: Start) -> Result<Self, Error> {
        let movie = MovieSamples::new(start.tables, &mut input)?;
        Ok(Self {
            input,
            movie: Some(movie),
            fragmented: start.fragmented,
            fragment: Fragment::default(),
            of: Of {
                track: start.track.id,
                entries: start.track.entries,
                defaults: start.defaults,
            },
            movie_at: start.movie_at,
            media: None,
            reached: 0,
            time: None,
            left: 0,
            frame: 0,
            sample: 0,
            pending: None,
            ending: None,
            summary: Summary::default(),
            clock: Clock::new(start.track.timescale),
            track: start.track,
        })
    }

    /// Some bytes of the track; 0 at its end.
    fn some(&mut self, out: &mut [u8]) -> Result<usize, Error> {
        loop {
            if self.frame > 0 {
                let want = self.frame.min(out.len() as u64) as usize;
                let n = self.input.read(&mut out[..want])?;
                if n == 0 {
                    return Err(Error::Cut {
                        offset: self.input.offset(),
                    });
                }
                self.frame -= n as u64;
                self.left -= n as u64;
                self.summary.samples += u64::from(self.left == 0);
                return Ok(n);
            }
            if self.left > 0 {
                self.frame()?;
                continue;
            }
            let Some(sample) = self.sample()? else {
                return Ok(0);
            };
            self.reach(&sample)?;
            let track_offset = self.summary.bytes;
            self.clock.sample(&sample, track_offset);
            self.sample = sample.place;
            self.left = u64::from(sample.size);
        }
    }

    /// Holds the next frame of a sample against what is left of it. What
    /// does not fit is told and given out as it is: where samples begin is
    /// known from the tables, and a decoder judges frames better.
    fn frame(&mut self) -> Result<(), Error> {
        let codec = self.track.codec.unwrap_or(Codec::Eac3);
        let head = self.input.peek(frames::HEAD)?;
        let long = self.left.min(frames::HEAD as u64) as usize;
        let whole = head.len() >= long;
        let head = &head[..head.len().min(long)];
        let synced = codec != Codec::TrueHd || self.summary.bytes > 0 || frames::major_sync(head);
        let length = frames::length(codec, head).map(u64::from);
        // a TrueHD access unit and an AC-3 syncframe are samples of their
        // own; of E-AC-3 there may be more than one in a sample
        let fits = length.is_some_and(|length| match codec {
            Codec::Eac3 => length <= self.left,
            _ => length == self.left,
        });
        self.frame = length.filter(|_| fits).unwrap_or(self.left);
        // an input that ends here is cut, which is said behind its last byte
        if !whole || (fits && synced) {
            return Ok(());
        }
        Err(Error::Damaged {
            offset: self.sample,
            fault: if synced {
                Fault::SampleSize
            } else {
                Fault::NoMajorSync
            },
            resumes: true,
        })
    }

    /// The next sample, of `moov` first and of the fragments behind it.
    fn sample(&mut self) -> Result<Option<Sample>, Error> {
        if let Some(movie) = &mut self.movie {
            if let Some(sample) = movie.next(&mut self.input)? {
                return Ok(Some(sample));
            }
            self.time = movie.time;
            self.movie = None;
        }
        loop {
            if let Some(sample) = self.fragment.next(&self.of, &mut self.time)? {
                return Ok(Some(sample));
            }
            let header = match self.top() {
                // the tables say that the track is whole
                Err(error) if !self.fragmented && !matches!(error, Error::Io { .. }) => {
                    self.summary.tail = Some(error);
                    return Ok(None);
                }
                header => header?,
            };
            let Some(header) = header else {
                return Ok(None);
            };
            match &header.kind {
                b"moof" => self.fragment(&header)?,
                _ => self.enter(&header),
            }
        }
    }

    /// Reads a `moof`.
    fn fragment(&mut self, header: &Header) -> Result<(), Error> {
        let end = header.end.unwrap_or(header.data);
        let size = end - header.data;
        if size > limits::FRAGMENT {
            return Err(Error::damaged(header.at, Fault::FragmentTooLarge));
        }
        self.input.enter(header);
        let data = self.fragment.renew(header.at, header.data);
        self.input
            .pieces(size, |piece| data.extend_from_slice(piece))?;
        self.summary.fragments += u64::from(self.fragment.check(&self.of)?);
        Ok(())
    }

    /// Goes into media data.
    fn enter(&mut self, header: &Header) {
        self.input.enter(header);
        self.media = Some(header.end);
    }

    /// The next box in no other box that is media data or a fragment, before
    /// which the input then stands; `None` at the end of the input.
    fn top(&mut self) -> Result<Option<Header>, Error> {
        match self.media.take() {
            None => {}
            Some(Some(end)) => self.input.skip_to(end)?,
            // they are the last there is
            Some(None) => {
                self.media = Some(None);
                return Ok(None);
            }
        }
        loop {
            let Some(header) = self.input.header(None)? else {
                return Ok(None);
            };
            let at = header.at;
            match &header.kind {
                b"mdat" | b"moof" => return Ok(Some(header)),
                b"moov" | b"!mov" if at != self.movie_at => {
                    return Err(Error::damaged(at, Fault::Repeated));
                }
                b"!mof" => return Err(Error::damaged(at, Fault::CompressedMovie)),
                b"moov" | b"ftyp" | b"styp" | b"free" | b"skip" | b"wide" | b"uuid" | b"pdin"
                | b"sidx" | b"ssix" | b"prft" | b"emsg" | b"meta" | b"udta" | b"mfra" => {}
                _ => self.summary.unknown_boxes += 1,
            }
            let size = Error::damaged(at, Fault::Size);
            self.input.skip_to(header.end.ok_or(size)?)?;
        }
    }

    /// Goes to where `sample` is, which has to be in media data and behind
    /// the sample before it.
    fn reach(&mut self, sample: &Sample) -> Result<(), Error> {
        let damaged = |fault| Err(Error::damaged(sample.from, fault));
        let place = sample.place;
        if sample.size == 0 {
            return damaged(Fault::EmptySample);
        }
        if sample.size > limits::SAMPLE {
            return damaged(Fault::SampleTooLarge);
        }
        if place < self.reached {
            return damaged(Fault::Backwards);
        }
        let Some(end) = place.checked_add(u64::from(sample.size)) else {
            return damaged(Fault::OutsideMedia);
        };
        loop {
            if place < self.input.offset() {
                return damaged(Fault::OutsideMedia);
            }
            if let Some(media) = self.media
                && media.is_none_or(|media| place < media)
            {
                if media.is_some_and(|media| end > media) {
                    return damaged(Fault::OutsideMedia);
                }
                self.input.skip_to(place)?;
                self.reached = end;
                return Ok(());
            }
            match self.top()? {
                // it was in a box that is passed over
                None if place < self.input.offset() => {}
                None => {
                    return Err(Error::Cut {
                        offset: self.input.offset(),
                    });
                }
                Some(header) if &header.kind == b"mdat" => self.enter(&header),
                Some(header) => return Err(Error::damaged(header.at, Fault::Order)),
            }
        }
    }
}

impl<R: Read> Read for TrackReader<R> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        let mut done = 0;
        while done < out.len() {
            if done == 0
                && let Some(error) = self.pending.take()
            {
                return Err(error.into());
            }
            match &self.ending {
                None => {}
                Some(Ending::Stopped(error)) if done == 0 => return Err(error.clone().into()),
                Some(_) => break,
            }
            match self.some(&mut out[done..]) {
                Ok(0) => self.ending = Some(Ending::Clean),
                Ok(n) => {
                    done += n;
                    self.summary.bytes += n as u64;
                }
                Err(error @ Error::Damaged { resumes: true, .. }) => {
                    self.summary.damages += 1;
                    self.pending = Some(error);
                    if done > 0 {
                        break;
                    }
                }
                Err(error) => self.ending = Some(Ending::Stopped(error)),
            }
        }
        Ok(done)
    }
}

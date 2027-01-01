//! The bytes of one track.

use std::io::{self, Read};

use crate::ebml::{self, Home, home, id};
use crate::error::{Error, Fault};
use crate::input::{Header, Input};
use crate::limits;
use crate::timing::{Clock, Mark, Stamp, Timing};
use crate::tracks::Track;

/// The most frames a block laces: their number less one is one byte.
const LACES: usize = 256;

/// How a track ended.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub enum Ending {
    /// Where the file ends it: at the end of the `Segment`, or, where its
    /// size is unknown, at the end of the input between two elements.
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
    /// The whole frames among them. The frame an input is cut in is not one.
    pub frames: u64,
    /// The blocks they came in.
    pub blocks: u64,
    /// The errors that were passed on and read past: the track is missing a
    /// block, or the rest of a cluster, for each.
    pub damages: u64,
    /// Elements in and around the clusters whose id RFC 9559 does not have
    /// there. They are passed over, as the format wants it; one can also be a
    /// block whose id was damaged.
    pub unknown_elements: u64,
    /// Blocks of a track that is not in the list. They are passed over; one
    /// can also be a block of this track whose number was damaged.
    pub stray_blocks: u64,
    /// Where something other than padding follows the end of the `Segment`:
    /// another file joined to this one, for example. It is not read.
    pub data_after_segment: Option<u64>,
}

#[derive(Debug, Clone, Copy)]
struct Cluster {
    /// `None` when its size is unknown.
    end: Option<u64>,
    timestamp: Option<u64>,
}

/// A `BlockGroup`, whose duration may come before or after its block.
#[derive(Debug, Clone, Copy)]
struct Group {
    end: u64,
    /// It held a block of the track.
    ours: bool,
    duration: Option<u64>,
}

/// The bytes of one track, one frame after another.
///
/// [`Read::read`] gives 0 only at the end of the track, and an error only
/// when it has no byte to give: an error met behind some bytes is the answer
/// of the next call. [`Error::of`] has the [`Error`] behind an
/// [`io::Error`]. After one that [`resumes`](Error::Damaged::resumes) the
/// next read goes on behind the damage; any other is given again to every
/// further read.
#[derive(Debug)]
pub struct TrackReader<R> {
    input: Input<R>,
    segment_end: Option<u64>,
    track: Track,
    /// The numbers of all tracks.
    numbers: Vec<u64>,
    cluster: Option<Cluster>,
    group: Option<Group>,
    /// The end of the block whose header is being read.
    block: Option<u64>,
    /// Where to go on behind damage.
    resume: Option<u64>,
    /// The frame sizes of the current block, how many there are, and how
    /// many were begun.
    sizes: [u64; LACES],
    laces: usize,
    lace: usize,
    /// Stripped bytes that still go before the current frame.
    strip_left: usize,
    /// Bytes of the current frame that are still to be read.
    left: u64,
    pending: Option<Error>,
    ending: Option<Ending>,
    summary: Summary,
    clock: Clock,
}

impl<R> TrackReader<R> {
    pub(crate) fn new(
        input: Input<R>,
        segment_end: Option<u64>,
        timestamp_scale: u64,
        track: Track,
        numbers: Vec<u64>,
    ) -> Self {
        Self {
            input,
            segment_end,
            clock: Clock::new(timestamp_scale, &track),
            track,
            numbers,
            cluster: None,
            group: None,
            block: None,
            resume: None,
            sizes: [0; LACES],
            laces: 0,
            lace: 0,
            strip_left: 0,
            left: 0,
            pending: None,
            ending: None,
            summary: Summary::default(),
        }
    }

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

    /// What the timestamps say so far.
    #[must_use]
    pub fn timing(&self) -> &Timing {
        &self.clock.timing
    }
}

/// What came of an element.
enum Step {
    /// A block of the track, which begins here in the input.
    Block(u64),
    /// Nothing to give out.
    On,
    /// The end of the track.
    End,
}

impl<R: Read> TrackReader<R> {
    /// Reads as [`Read::read`] does, and tells `on` of every block that
    /// begins: when it does, so before the bytes that follow it, and in the
    /// order of the track. A block without a byte is told of as well.
    ///
    /// # Errors
    /// Those of [`Read::read`].
    pub fn read_stamped(&mut self, out: &mut [u8], mut on: impl FnMut(Stamp)) -> io::Result<usize> {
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
            match self.some(&mut out[done..], &mut on) {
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

    /// Some bytes of the track; 0 at its end.
    fn some(&mut self, out: &mut [u8], on: &mut impl FnMut(Stamp)) -> Result<usize, Error> {
        loop {
            if self.strip_left > 0 {
                let from = self.track.stripped.len() - self.strip_left;
                let n = self.strip_left.min(out.len());
                out[..n].copy_from_slice(&self.track.stripped[from..from + n]);
                self.strip_left -= n;
                return Ok(n);
            }
            if self.left > 0 {
                let want = self.left.min(out.len() as u64) as usize;
                let n = self.input.read(&mut out[..want])?;
                if n == 0 {
                    return Err(Error::Cut {
                        offset: self.input.offset(),
                    });
                }
                self.left -= n as u64;
                self.summary.frames += u64::from(self.left == 0);
                return Ok(n);
            }
            if self.lace < self.laces {
                // no header goes before a frame the input has nothing of
                if !self.track.stripped.is_empty() && self.input.peek(1)?.is_empty() {
                    return Err(Error::Cut {
                        offset: self.input.offset(),
                    });
                }
                self.left = self.sizes[self.lace];
                self.strip_left = self.track.stripped.len();
                self.lace += 1;
                self.summary.frames += u64::from(self.left == 0);
                continue;
            }
            if let Some(target) = self.resume.take() {
                self.input.skip_to(target)?;
            }
            match self.element().map_err(|error| self.placed(error))? {
                Step::Block(offset) => on(Stamp {
                    track_offset: self.summary.bytes,
                    offset,
                    timestamp_ns: self.clock.last,
                    tick_ns: self.clock.tick_ns,
                    frames: self.laces as u64,
                }),
                Step::On => {}
                Step::End => return Ok(0),
            }
        }
    }

    /// Finds where the track goes on behind `error`: at the end of the block
    /// or of the cluster it is in, when that has been stated.
    fn placed(&mut self, error: Error) -> Error {
        let Error::Damaged { offset, fault, .. } = error else {
            return error;
        };
        self.resume = self.block.take();
        if self.resume.is_none() {
            self.resume = self.cluster.and_then(|cluster| cluster.end);
            self.group = None;
        }
        Error::Damaged {
            offset,
            fault,
            resumes: self.resume.is_some(),
        }
    }

    /// Reads one element header and what is needed of the element.
    fn element(&mut self) -> Result<Step, Error> {
        let at = self.input.offset();
        if self.group.is_some_and(|group| group.end == at) {
            self.group = None;
        }
        if self.group.is_none() && self.cluster.is_some_and(|c| c.end == Some(at)) {
            self.cluster = None;
        }
        if self.segment_end == Some(at) {
            return self.after_segment().map(|()| Step::End);
        }
        let cluster_end = self.cluster.and_then(|cluster| cluster.end);
        let group_end = self.group.map(|group| group.end);
        let parent = group_end.or(cluster_end).or(self.segment_end);
        let Some(header) = self.input.header(parent)? else {
            // an end that was stated is still to come
            return match parent {
                Some(_) => Err(Error::Cut { offset: at }),
                None => Ok(Step::End),
            };
        };
        let here = match (self.group, self.cluster) {
            (Some(_), _) => Home::BlockGroup,
            (None, Some(_)) => Home::Cluster,
            (None, None) => Home::Segment,
        };
        match home(header.id) {
            Some(home) if home == here => self.known(&header),
            Some(Home::Anywhere) => self.pass(&header),
            None => {
                self.summary.unknown_elements += 1;
                self.pass(&header)
            }
            // RFC 8794, section 6.2: an element of an outer level ends one of
            // unknown size
            Some(Home::Segment | Home::Root) if here == Home::Cluster && cluster_end.is_none() => {
                self.cluster = None;
                Ok(Step::On)
            }
            Some(Home::Root) if here == Home::Segment && self.segment_end.is_none() => {
                self.summary.data_after_segment = Some(at);
                Ok(Step::End)
            }
            Some(_) => Err(Error::damaged(at, Fault::Misplaced)),
        }
    }

    /// Goes over an element.
    fn pass(&mut self, header: &Header) -> Result<Step, Error> {
        self.input.skip_to(header.known_end()?)?;
        Ok(Step::On)
    }

    /// An element where it belongs.
    fn known(&mut self, header: &Header) -> Result<Step, Error> {
        match header.id {
            id::CLUSTER => {
                self.input.enter(header);
                self.cluster = Some(Cluster {
                    end: header.end,
                    timestamp: None,
                });
                Ok(Step::On)
            }
            id::TIMESTAMP => {
                let value = self.uint(header)?;
                if let Some(cluster) = &mut self.cluster {
                    cluster.timestamp = Some(value);
                }
                Ok(Step::On)
            }
            id::BLOCK_GROUP => {
                self.group = Some(Group {
                    end: header.known_end()?,
                    ours: false,
                    duration: None,
                });
                self.input.enter(header);
                Ok(Step::On)
            }
            id::SIMPLE_BLOCK | id::BLOCK => self.block(header),
            id::BLOCK_DURATION => {
                let ticks = self.uint(header)?;
                if let Some(group) = &mut self.group {
                    group.duration = Some(ticks);
                    if group.ours {
                        self.clock.duration(ticks);
                    }
                }
                Ok(Step::On)
            }
            _ => self.pass(header),
        }
    }

    fn uint(&mut self, header: &Header) -> Result<u64, Error> {
        let size = header.known_end()? - header.data;
        if size > 8 {
            return Err(Error::damaged(header.at, Fault::Value));
        }
        self.input.enter(header);
        let bytes = self.input.peek(size as usize)?;
        let have = bytes.len() as u64;
        let value = ebml::uint(bytes).flatten().unwrap_or(0);
        if have < size {
            return Err(Error::Cut {
                offset: self.input.offset() + have,
            });
        }
        self.input.consume(size as usize);
        Ok(value)
    }

    /// The header of a block (RFC 9559, section 10), and its laces when it
    /// is one of the track. Nothing of a block is given out before all of
    /// its frame sizes are known to fit it.
    fn block(&mut self, header: &Header) -> Result<Step, Error> {
        let at = header.at;
        let end = header.known_end()?;
        self.block = Some(end);
        self.input.enter(header);
        let (number, _) = self.input.vint(end, at)?;
        if number != self.track.number {
            self.summary.stray_blocks += u64::from(!self.numbers.contains(&number));
            self.input.skip_to(end)?;
            self.block = None;
            return Ok(Step::On);
        }
        if end - header.data > limits::BLOCK {
            return Err(Error::damaged(at, Fault::BlockTooLarge));
        }
        let relative = i16::from_be_bytes(self.input.bytes(end, at)?);
        let [flags] = self.input.bytes(end, at)?;
        let laces = self.lacing(flags, end, at)?;
        let stripped = self.track.stripped.len() as u64;
        let mut sizes = self.sizes[..laces].iter();
        if sizes.any(|size| stripped > size * limits::STRIPPED_RATIO) {
            return Err(Error::damaged(at, Fault::StrippedFrame));
        }
        self.block = None;
        self.laces = laces;
        self.lace = 0;
        self.summary.blocks += 1;
        self.clock.block(&Mark {
            offset: at,
            track_offset: self.summary.bytes,
            cluster: self.cluster.and_then(|cluster| cluster.timestamp),
            relative,
            frames: laces as u64,
        });
        if let Some(group) = &mut self.group {
            group.ours = true;
            if let Some(ticks) = group.duration {
                self.clock.duration(ticks);
            }
        }
        Ok(Step::Block(at))
    }

    /// Reads the frame sizes of a block into `sizes`; how many there are.
    fn lacing(&mut self, flags: u8, end: u64, at: u64) -> Result<usize, Error> {
        let wrong = Error::damaged(at, Fault::Lacing);
        let kind = flags >> 1 & 3;
        if kind == 0 {
            self.sizes[0] = end - self.input.offset();
            return Ok(1);
        }
        let [last] = self.input.bytes(end, at)?;
        let last = usize::from(last);
        let laces = last + 1;
        if kind == 2 {
            let room = end - self.input.offset();
            if !room.is_multiple_of(laces as u64) {
                return Err(wrong);
            }
            self.sizes[..laces].fill(room / laces as u64);
            return Ok(laces);
        }
        // The block bounds every size and their sum, so neither can outgrow
        // its number: each step below is refused beyond `end`.
        let mut sum = 0;
        for i in 0..last {
            let size = if kind == 1 {
                let mut size = 0;
                loop {
                    let [byte] = self.input.bytes(end, at)?;
                    size += u64::from(byte);
                    if byte != 255 {
                        break size;
                    }
                }
            } else {
                let (value, len) = self.input.vint(end, at)?;
                if i == 0 {
                    value
                } else {
                    // section 10.3.3: a difference, shifted to be unsigned
                    let shift = (1i64 << (7 * len - 1)) - 1;
                    (self.sizes[i - 1] as i64 + (value as i64 - shift))
                        .try_into()
                        .map_err(|_| wrong.clone())?
                }
            };
            sum += size;
            if sum > end - self.input.offset() {
                return Err(wrong);
            }
            self.sizes[i] = size;
        }
        self.sizes[last] = end - self.input.offset() - sum;
        Ok(laces)
    }

    /// Looks at what follows a `Segment` whose end was stated.
    fn after_segment(&mut self) -> Result<(), Error> {
        loop {
            let at = self.input.offset();
            let end = match self.input.header(None) {
                Ok(None) => return Ok(()),
                Ok(Some(header)) if home(header.id) == Some(Home::Anywhere) => header.end,
                Err(error @ Error::Io { .. }) => return Err(error),
                Ok(Some(_)) | Err(_) => None,
            };
            match end.map(|end| self.input.skip_to(end)) {
                Some(Ok(())) => {}
                Some(Err(error @ Error::Io { .. })) => return Err(error),
                None | Some(Err(_)) => {
                    self.summary.data_after_segment = Some(at);
                    return Ok(());
                }
            }
        }
    }
}

impl<R: Read> Read for TrackReader<R> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        self.read_stamped(out, |_| {})
    }
}

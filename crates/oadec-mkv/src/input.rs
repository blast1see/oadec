//! The input behind one fixed buffer: a pipe that is read forward, or a file
//! that is seeked over what nobody asked for.

use std::fmt;
use std::io::{self, Read, Seek, SeekFrom};
use std::sync::Arc;

use crate::ebml::{self, Bad, HEADER};
use crate::error::{Error, Fault};
use crate::limits;

/// How an input that can seek does.
struct Seeker<R> {
    seek: fn(&mut R, SeekFrom) -> io::Result<u64>,
    /// Where offset 0 is.
    base: u64,
    /// The bytes from there to the end, when the input was opened.
    len: u64,
}

/// A forward reader with offsets and a look ahead.
pub(crate) struct Input<R> {
    inner: R,
    seeker: Option<Seeker<R>>,
    buf: Box<[u8]>,
    start: usize,
    end: usize,
    /// The offset of `buf[start]`.
    offset: u64,
}

impl<R> fmt::Debug for Input<R> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Input")
            .field("offset", &self.offset)
            .field("seekable", &self.seekable())
            .finish_non_exhaustive()
    }
}

/// An element header in the input, which still stands before it.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Header {
    pub id: u32,
    /// Where it begins.
    pub at: u64,
    /// Where its data begins.
    pub data: u64,
    /// Where its data ends; `None` for an unknown size.
    pub end: Option<u64>,
}

impl Header {
    /// Where the data ends, of an element that has to say so.
    pub fn known_end(&self) -> Result<u64, Error> {
        self.end.ok_or(Error::damaged(self.at, Fault::UnknownSize))
    }
}

impl<R> Input<R> {
    fn build(inner: R, seeker: Option<Seeker<R>>) -> Self {
        Self {
            inner,
            seeker,
            buf: vec![0; limits::BUFFER].into_boxed_slice(),
            start: 0,
            end: 0,
            offset: 0,
        }
    }

    pub fn offset(&self) -> u64 {
        self.offset
    }

    pub fn seekable(&self) -> bool {
        self.seeker.is_some()
    }

    fn buffered(&self) -> &[u8] {
        &self.buf[self.start..self.end]
    }

    /// Takes `n` buffered bytes.
    pub fn consume(&mut self, n: usize) {
        debug_assert!(n <= self.end - self.start);
        self.start += n;
        self.offset += n as u64;
    }

    /// The offset of the end of what has been read.
    fn reached(&self) -> u64 {
        self.offset.saturating_add(self.buffered().len() as u64)
    }

    fn cut(&self) -> Error {
        Error::Cut {
            offset: self.reached(),
        }
    }

    fn io(&self, source: io::Error) -> Error {
        Error::Io {
            offset: self.reached(),
            source: Arc::new(source),
        }
    }
}

impl<R: Read + Seek> Input<R> {
    /// An input that can seek.
    pub fn seeking(mut inner: R) -> Result<Self, Error> {
        let ends = |inner: &mut R| {
            let base = inner.stream_position()?;
            let end = inner.seek(SeekFrom::End(0))?;
            inner.seek(SeekFrom::Start(base))?;
            Ok((base, end.saturating_sub(base)))
        };
        let (base, len) = ends(&mut inner).map_err(|source: io::Error| Error::Io {
            offset: 0,
            source: Arc::new(source),
        })?;
        let seek = R::seek;
        Ok(Self::build(inner, Some(Seeker { seek, base, len })))
    }
}

impl<R: Read> Input<R> {
    /// An input that is read forward only.
    pub fn forward(inner: R) -> Self {
        Self::build(inner, None)
    }

    /// One read of the inner input into `buf[end..]`; the bytes that came.
    fn fill(&mut self) -> Result<usize, Error> {
        loop {
            match self.inner.read(&mut self.buf[self.end..]) {
                Ok(n) => {
                    self.end += n;
                    return Ok(n);
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => return Err(self.io(e)),
            }
        }
    }

    /// The next bytes without taking them: `n` of them, or as many as there
    /// are before the end of the input.
    pub fn peek(&mut self, n: usize) -> Result<&[u8], Error> {
        if self.end - self.start < n {
            self.buf.copy_within(self.start..self.end, 0);
            self.end -= self.start;
            self.start = 0;
            while self.end < n && self.fill()? > 0 {}
        }
        let have = n.min(self.end - self.start);
        Ok(&self.buf[self.start..self.start + have])
    }

    /// Up to `out.len()` bytes; 0 at the end of the input.
    pub fn read(&mut self, out: &mut [u8]) -> Result<usize, Error> {
        if self.start == self.end {
            self.start = 0;
            self.end = 0;
            if out.len() >= self.buf.len() {
                loop {
                    match self.inner.read(out) {
                        Ok(n) => {
                            self.offset += n as u64;
                            return Ok(n);
                        }
                        Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                        Err(e) => return Err(self.io(e)),
                    }
                }
            }
            self.fill()?;
        }
        let have = self.buffered();
        let n = have.len().min(out.len());
        out[..n].copy_from_slice(&have[..n]);
        self.consume(n);
        Ok(n)
    }

    /// `N` bytes before `end`, which is the end of the block they are in.
    pub fn bytes<const N: usize>(&mut self, end: u64, at: u64) -> Result<[u8; N], Error> {
        if end - self.offset < N as u64 {
            return Err(Error::damaged(at, Fault::BlockHeader));
        }
        let Ok(bytes) = self.peek(N)?.try_into() else {
            return Err(self.cut());
        };
        self.consume(N);
        Ok(bytes)
    }

    /// A variable-size integer before `end`.
    pub fn vint(&mut self, end: u64, at: u64) -> Result<(u64, usize), Error> {
        let room = (end - self.offset).min(8) as usize;
        let bytes = self.peek(room)?;
        let whole = bytes.len() == room;
        match ebml::vint(bytes) {
            Ok((value, len)) => {
                self.consume(len);
                Ok((value, len))
            }
            Err(Bad::Short) if !whole => Err(self.cut()),
            Err(_) => Err(Error::damaged(at, Fault::BlockHeader)),
        }
    }

    /// The element header the input stands before, inside an element that
    /// ends at `parent`; `None` at the end of the input.
    pub fn header(&mut self, parent: Option<u64>) -> Result<Option<Header>, Error> {
        let at = self.offset;
        let room = parent.map_or(HEADER as u64, |end| (end - at).min(HEADER as u64)) as usize;
        let bytes = self.peek(room)?;
        if bytes.is_empty() {
            return Ok(None);
        }
        let whole = bytes.len() == room;
        let (id, size, len) = match ebml::header(bytes) {
            Ok(header) => header,
            Err(Bad::Short) if !whole => return Err(self.cut()),
            Err(Bad::Short) => return Err(Error::damaged(at, Fault::PastParent)),
            Err(Bad::Never(fault)) => return Err(Error::damaged(at, fault)),
        };
        let past = Error::damaged(at, Fault::PastParent);
        let Some(data) = at.checked_add(len as u64) else {
            return Err(past);
        };
        let end = match size {
            None => None,
            Some(size) => match data.checked_add(size) {
                Some(end) if parent.is_none_or(|parent| end <= parent) => Some(end),
                _ => return Err(past),
            },
        };
        Ok(Some(Header { id, at, data, end }))
    }

    /// Takes a header [`Self::header`] gave.
    pub fn enter(&mut self, header: &Header) {
        self.consume((header.data - header.at) as usize);
    }

    /// The data of `header` in memory, which grows as they arrive and not by
    /// what the header says. They come off `budget`.
    pub fn load(&mut self, header: &Header, budget: &mut u64) -> Result<Vec<u8>, Error> {
        let size = header.known_end()? - header.data;
        *budget = budget
            .checked_sub(size)
            .ok_or(Error::damaged(header.at, Fault::MetadataTooLarge))?;
        self.enter(header);
        let mut data = Vec::new();
        while (data.len() as u64) < size {
            if self.peek(1)?.is_empty() {
                return Err(self.cut());
            }
            let have = self.buffered();
            let n = have.len().min(size as usize - data.len());
            data.extend_from_slice(&have[..n]);
            self.consume(n);
        }
        Ok(data)
    }

    /// Goes forward to `target`, over the bytes before it.
    pub fn skip_to(&mut self, target: u64) -> Result<(), Error> {
        loop {
            let have = self.end - self.start;
            let left = target - self.offset;
            if left <= have as u64 {
                self.consume(left as usize);
                return Ok(());
            }
            self.consume(have);
            // what fits in the buffer is read: a seek would cost a read too
            if left - have as u64 > limits::BUFFER as u64
                && let Some(seeker) = &self.seeker
            {
                if target > seeker.len {
                    return Err(Error::Cut { offset: seeker.len });
                }
                return self.jump(target);
            }
            self.start = 0;
            self.end = 0;
            if self.fill()? == 0 {
                return Err(self.cut());
            }
        }
    }

    /// Goes to `target` of an input that can seek, forward or back.
    pub fn jump(&mut self, target: u64) -> Result<(), Error> {
        let Some(Seeker { seek, base, .. }) = &self.seeker else {
            unreachable!("only an input that can seek is told to");
        };
        let place = base.checked_add(target);
        place
            .ok_or(io::ErrorKind::InvalidInput.into())
            .and_then(|place| seek(&mut self.inner, SeekFrom::Start(place)))
            .map_err(|e| Error::Io {
                offset: target,
                source: Arc::new(e),
            })?;
        self.start = 0;
        self.end = 0;
        self.offset = target;
        Ok(())
    }

    /// Whether `target` is before the end of an input that can seek.
    pub fn holds(&self, target: u64) -> bool {
        self.seeker.as_ref().is_some_and(|s| target < s.len)
    }
}

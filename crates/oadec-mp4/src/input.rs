//! The input behind one fixed buffer: a pipe that is read forward, or a file
//! that is seeked over what nobody asked for and read at other places for
//! its tables.

use std::fmt;
use std::io::{self, Read, Seek, SeekFrom};
use std::sync::Arc;

use crate::boxes::{self, Bad, HEADER, Kind};
use crate::error::{Error, Fault};
use crate::limits;

/// How an input that can seek does.
struct Seeker<R> {
    seek: fn(&mut R, SeekFrom) -> io::Result<u64>,
    /// Where offset 0 is.
    base: u64,
    /// The bytes from there to the end, when the input was opened.
    len: u64,
    /// The offset the input itself stands at.
    stands: u64,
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

/// A box header in the input, which still stands before it.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Header {
    pub kind: Kind,
    /// Where it begins.
    pub at: u64,
    /// Where its data begin.
    pub data: u64,
    /// Where its data end; `None` where they go on to the end of the input,
    /// which only an `mdat` in no other box may.
    pub end: Option<u64>,
}

/// A box inside another, whose header has been taken.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Inner {
    pub kind: Kind,
    pub at: u64,
    pub end: u64,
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
    fn consume(&mut self, n: usize) {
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
}

fn failed(offset: u64, source: io::Error) -> Error {
    Error::Io {
        offset,
        source: Arc::new(source),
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
        let (base, len) = ends(&mut inner).map_err(|source| failed(0, source))?;
        let seeker = Seeker {
            seek: R::seek,
            base,
            len,
            stands: 0,
        };
        Ok(Self::build(inner, Some(seeker)))
    }
}

/// One read of `inner`, which stands at `offset`.
fn once<R: Read>(inner: &mut R, offset: u64, out: &mut [u8]) -> Result<usize, Error> {
    loop {
        match inner.read(out) {
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            done => return done.map_err(|e| failed(offset, e)),
        }
    }
}

impl<R: Read> Input<R> {
    /// An input that is read forward only.
    pub fn forward(inner: R) -> Self {
        Self::build(inner, None)
    }

    /// Puts an input that can seek where `offset` is read next.
    fn stand(&mut self, offset: u64) -> Result<(), Error> {
        if let Some(seeker) = &mut self.seeker
            && seeker.stands != offset
        {
            let place = seeker.base.checked_add(offset);
            place
                .ok_or(io::ErrorKind::InvalidInput.into())
                .and_then(|place| (seeker.seek)(&mut self.inner, SeekFrom::Start(place)))
                .map_err(|e| failed(offset, e))?;
            seeker.stands = offset;
        }
        Ok(())
    }

    fn moved(&mut self, n: usize) {
        if let Some(seeker) = &mut self.seeker {
            seeker.stands += n as u64;
        }
    }

    /// One read of the inner input into `buf[end..]`; the bytes that came.
    fn fill(&mut self) -> Result<usize, Error> {
        let at = self.reached();
        self.stand(at)?;
        let n = once(&mut self.inner, at, &mut self.buf[self.end..])?;
        self.moved(n);
        self.end += n;
        Ok(n)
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
                self.stand(self.offset)?;
                let n = once(&mut self.inner, self.offset, out)?;
                self.moved(n);
                self.offset += n as u64;
                return Ok(n);
            }
            self.fill()?;
        }
        let have = self.buffered();
        let n = have.len().min(out.len());
        out[..n].copy_from_slice(&have[..n]);
        self.consume(n);
        Ok(n)
    }

    /// All of `out` from `offset` of an input that can seek. Where the input
    /// is read next does not change.
    pub fn read_at(&mut self, offset: u64, out: &mut [u8]) -> Result<(), Error> {
        self.stand(offset)?;
        let mut done = 0;
        while done < out.len() {
            let at = offset + done as u64;
            let n = once(&mut self.inner, at, &mut out[done..])?;
            if n == 0 {
                return Err(Error::Cut { offset: at });
            }
            self.moved(n);
            done += n;
        }
        Ok(())
    }

    /// The box header the input stands before, inside a box that ends at
    /// `parent`; `None` at the end of the input.
    pub fn header(&mut self, parent: Option<u64>) -> Result<Option<Header>, Error> {
        let at = self.offset;
        let room = parent.map_or(HEADER as u64, |end| (end - at).min(HEADER as u64)) as usize;
        let bytes = self.peek(room)?;
        if bytes.is_empty() {
            return Ok(None);
        }
        let whole = bytes.len() == room;
        let (kind, size, len) = match boxes::header(bytes) {
            Ok(header) => header,
            Err(Bad::Short) if !whole => return Err(self.cut()),
            Err(Bad::Short) => return Err(Error::damaged(at, Fault::PastParent)),
            Err(Bad::Never(fault)) => return Err(Error::damaged(at, fault)),
        };
        let end = match size {
            None if parent.is_none() && &kind == b"mdat" => None,
            None => return Err(Error::damaged(at, Fault::Size)),
            Some(size) => match at.checked_add(size) {
                Some(end) if parent.is_none_or(|parent| end <= parent) => Some(end),
                _ => return Err(Error::damaged(at, Fault::PastParent)),
            },
        };
        Ok(Some(Header {
            kind,
            at,
            data: at.saturating_add(len as u64),
            end,
        }))
    }

    /// Takes a header [`Self::header`] gave.
    pub fn enter(&mut self, header: &Header) {
        self.consume((header.data - header.at) as usize);
    }

    /// Takes the header of the next box in one that ends at `parent`; `None`
    /// at that end.
    pub fn inner(&mut self, parent: u64) -> Result<Option<Inner>, Error> {
        if self.offset == parent {
            return Ok(None);
        }
        let header = self.header(Some(parent))?.ok_or(self.cut())?;
        self.enter(&header);
        Ok(Some(Inner {
            kind: header.kind,
            at: header.at,
            end: header.end.unwrap_or(parent),
        }))
    }

    /// The next `N` bytes, which are fields of the box `of`.
    pub fn fields<const N: usize>(&mut self, of: &Inner) -> Result<[u8; N], Error> {
        if of.end - self.offset < N as u64 {
            return Err(Error::damaged(of.at, Fault::Short));
        }
        let Ok(bytes) = self.peek(N)?.try_into() else {
            return Err(self.cut());
        };
        self.consume(N);
        Ok(bytes)
    }

    /// The next `size` bytes, handed to `take` as they arrive.
    pub fn pieces(&mut self, size: u64, mut take: impl FnMut(&[u8])) -> Result<(), Error> {
        let mut left = size;
        while left > 0 {
            if self.peek(1)?.is_empty() {
                return Err(self.cut());
            }
            let have = self.buffered();
            let n = left.min(have.len() as u64) as usize;
            take(&have[..n]);
            self.consume(n);
            left -= n as u64;
        }
        Ok(())
    }

    /// The next `size` bytes into `data`, which is empty. It grows as they
    /// arrive, and to no more than `size`: twice as large each time, and to
    /// all of it once [`limits::AHEAD`] are there, so that little is held
    /// twice while it moves.
    pub fn collect(&mut self, size: u64, data: &mut Vec<u8>) -> Result<(), Error> {
        self.pieces(size, |piece| {
            let need = data.len() + piece.len();
            if data.capacity() < need {
                let room = if need < limits::AHEAD {
                    size.min(2 * need as u64) as usize
                } else {
                    size as usize
                };
                data.reserve_exact(room - data.len());
            }
            data.extend_from_slice(piece);
        })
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
                    // a file may have grown since it was opened
                    let offset = seeker.len.max(self.offset);
                    self.jump(offset);
                    return Err(Error::Cut { offset });
                }
                self.jump(target);
                return Ok(());
            }
            self.start = 0;
            self.end = 0;
            if self.fill()? == 0 {
                return Err(self.cut());
            }
        }
    }

    /// Makes `target` of an input that can seek what is read next, forward
    /// or back.
    pub fn jump(&mut self, target: u64) {
        debug_assert!(self.seekable());
        self.start = 0;
        self.end = 0;
        self.offset = target;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// However the bytes of a box arrive, and however many it says there are.
    #[test]
    fn memory_for_a_box_is_set_aside_as_it_arrives() {
        let size = limits::FRAGMENT as usize - 5;
        let bytes = vec![7; size];
        for (there, most) in [
            (0, 0),
            (1, 2),
            (1000, 2000),
            (limits::AHEAD - 1, 2 * limits::AHEAD),
            (limits::AHEAD, size),
            (size, size),
        ] {
            let mut data = Vec::new();
            let mut input = Input::forward(&bytes[..there]);
            let done = input.collect(size as u64, &mut data);
            assert_eq!(done.is_ok(), there == size);
            assert_eq!(data.len(), there);
            assert!(data.capacity() <= most, "{there}: {}", data.capacity());
        }
    }
}

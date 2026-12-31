//! Boxes (ISO/IEC 14496-12), and the fields in them.

use crate::error::{Error, Fault};

/// The four characters a box is named by.
pub(crate) type Kind = [u8; 4];

/// The longest box header: a 64-bit size and an extended type.
pub(crate) const HEADER: usize = 32;

/// How many bytes [`is_mp4`] looks at.
pub const SIGNATURE: usize = 8;

/// Whether an input that begins with `head`, its first [`SIGNATURE`] bytes,
/// is an MP4 file: whether they are the header of a box a file begins with.
/// No raw stream of the codecs that are read begins like that but one of
/// E-AC-3 with a `bsid` from 12 to 14, by its size as a box of 183 MiB or more.
#[must_use]
pub fn is_mp4(head: &[u8]) -> bool {
    let Some((size, kind)) = head.split_first_chunk::<4>() else {
        return false;
    };
    let size = u32::from_be_bytes(*size);
    match kind.first_chunk::<4>() {
        // a brand, a version and any number of brands
        Some(b"ftyp" | b"styp") => size >= 16 && size.is_multiple_of(4),
        Some(b"mdat") => size <= 1 || size >= 8,
        Some(b"moov" | b"moof" | b"free" | b"skip" | b"wide" | b"pdin" | b"sidx") => {
            size == 1 || size >= 8
        }
        _ => false,
    }
}

/// Why bytes are no box header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Bad {
    /// There are too few of them.
    Short,
    /// No more of them would help.
    Never(Fault),
}

/// The type, the size and the length of a box header. A size of `None` is
/// one that is not stated: the box goes on to the end of the file.
pub(crate) fn header(bytes: &[u8]) -> Result<(Kind, Option<u64>, usize), Bad> {
    let (size, rest) = bytes.split_first_chunk::<4>().ok_or(Bad::Short)?;
    let (kind, rest) = rest.split_first_chunk::<4>().ok_or(Bad::Short)?;
    let (size, mut len) = match u32::from_be_bytes(*size) {
        0 => (None, 8),
        1 => {
            let large = rest.first_chunk::<8>().ok_or(Bad::Short)?;
            (Some(u64::from_be_bytes(*large)), 16)
        }
        size => (Some(u64::from(size)), 8),
    };
    if kind == b"uuid" {
        len += 16;
    }
    if size.is_some_and(|size| size < len as u64) {
        return Err(Bad::Never(Fault::Size));
    }
    if bytes.len() < len {
        return Err(Bad::Short);
    }
    Ok((*kind, size, len))
}

/// A box in memory.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Child<'a> {
    pub kind: Kind,
    /// Where it begins in the input.
    pub at: u64,
    /// Where its data begin in what it is in.
    pub from: usize,
    pub data: &'a [u8],
    /// The extended type of a `uuid`.
    pub uuid: Option<&'a [u8]>,
}

/// The box that begins at `pos` of `data`, whose first byte is at `at` of
/// the input; `None` at the end of them.
pub(crate) fn child(data: &[u8], pos: usize, at: u64) -> Result<Option<Child<'_>>, Error> {
    let at = at + pos as u64;
    let rest = &data[pos..];
    if rest.is_empty() {
        return Ok(None);
    }
    let (kind, size, len) = header(rest).map_err(|bad| match bad {
        Bad::Short => Error::damaged(at, Fault::PastParent),
        Bad::Never(fault) => Error::damaged(at, fault),
    })?;
    let size = size.ok_or(Error::damaged(at, Fault::Size))?;
    let whole = usize::try_from(size).ok().and_then(|size| rest.get(..size));
    let whole = whole.ok_or(Error::damaged(at, Fault::PastParent))?;
    Ok(Some(Child {
        kind,
        at,
        from: pos + len,
        data: &whole[len..],
        uuid: (&kind == b"uuid").then(|| &whole[len - 16..len]),
    }))
}

impl Child<'_> {
    /// Where the box ends in what it is in.
    pub fn end(&self) -> usize {
        self.from + self.data.len()
    }

    pub fn fields(&self) -> Fields<'_> {
        Fields {
            data: self.data,
            at: self.at,
        }
    }
}

/// The fields of the box at `at`, taken one after another.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Fields<'a> {
    pub data: &'a [u8],
    pub at: u64,
}

impl<'a> Fields<'a> {
    pub fn take(&mut self, n: usize) -> Result<&'a [u8], Error> {
        let short = Error::damaged(self.at, Fault::Short);
        let (taken, rest) = self.data.split_at_checked(n).ok_or(short)?;
        self.data = rest;
        Ok(taken)
    }

    pub fn u16(&mut self) -> Result<u16, Error> {
        self.take(2).map(|b| uint(b) as u16)
    }

    pub fn u32(&mut self) -> Result<u32, Error> {
        self.take(4).map(|b| uint(b) as u32)
    }

    /// 64 bits where `long`, and 32 otherwise.
    pub fn time(&mut self, long: bool) -> Result<u64, Error> {
        self.take(if long { 8 } else { 4 }).map(uint)
    }

    /// The version and the flags of a `FullBox`.
    pub fn full(&mut self) -> Result<(u8, u32), Error> {
        let word = self.u32()?;
        Ok(((word >> 24) as u8, word & 0xff_ffff))
    }
}

/// Whether the times in the box at `at` have 64 bits, as in version 1, and not
/// 32, as in version 0. What any other `version` has is not known.
pub(crate) fn long(version: u8, at: u64) -> Result<bool, Error> {
    match version {
        0 => Ok(false),
        1 => Ok(true),
        _ => Err(Error::damaged(at, Fault::Version)),
    }
}

/// A big-endian number of at most eight bytes.
pub(crate) fn uint(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0, |n, &b| n << 8 | u64::from(b))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_header_states_a_size_that_holds_it() {
        let of = |size: u32, kind: &[u8; 4], rest: &[u8]| {
            header(&[&size.to_be_bytes()[..], kind, rest].concat())
        };
        assert_eq!(of(8, b"free", &[]), Ok((*b"free", Some(8), 8)));
        assert_eq!(of(0, b"mdat", &[]), Ok((*b"mdat", None, 8)));
        for size in 2..8 {
            assert_eq!(of(size, b"free", &[0; 24]), Err(Bad::Never(Fault::Size)));
        }
        let large = |size: u64| of(1, b"mdat", &size.to_be_bytes());
        assert_eq!(large(15), Err(Bad::Never(Fault::Size)));
        assert_eq!(large(16), Ok((*b"mdat", Some(16), 16)));
        assert_eq!(large(u64::MAX), Ok((*b"mdat", Some(u64::MAX), 16)));
        assert_eq!(of(1, b"mdat", &[0; 7]), Err(Bad::Short));
        assert_eq!(of(23, b"uuid", &[0; 16]), Err(Bad::Never(Fault::Size)));
        assert_eq!(of(24, b"uuid", &[0; 15]), Err(Bad::Short));
        assert_eq!(of(24, b"uuid", &[0; 16]), Ok((*b"uuid", Some(24), 24)));
        assert_eq!(header(&[0; 7]), Err(Bad::Short));
    }

    #[test]
    fn a_file_is_told_by_its_first_box() {
        let of = |size: u32, kind: &[u8; 4]| is_mp4(&[&size.to_be_bytes()[..], kind].concat());
        assert!(of(16, b"ftyp") && of(32, b"ftyp") && of(24, b"styp"));
        assert!(!of(12, b"ftyp") && !of(18, b"ftyp") && !of(1, b"ftyp") && !of(0, b"ftyp"));
        assert!(of(0, b"mdat") && of(1, b"mdat") && !of(7, b"mdat"));
        assert!(of(8, b"free") && of(1, b"moov") && !of(0, b"moov") && !of(2, b"moof"));
        assert!(!of(16, b"RIFF") && !is_mp4(b"\0\0\0\x10fty") && !is_mp4(&[]));
        // the first bytes of an access unit, of a syncframe and of Matroska
        assert!(!is_mp4(&[0x31, 0x2c, 0, 0, 0xf8, 0x72, 0x6f, 0xba]));
        assert!(!is_mp4(&[0x0b, 0x77, 0, 0, 0x14, 0x40, 0x43, 0xe1]));
        assert!(!is_mp4(&[0x1a, 0x45, 0xdf, 0xa3, 0, 0, 0, 0]));
    }
}

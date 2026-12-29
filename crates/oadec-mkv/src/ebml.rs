//! EBML (RFC 8794): variable-size integers, element headers, and the
//! children of an element that is in memory.

use crate::error::{Error, Fault};

/// An element header takes at most this many bytes: an id of four and a size
/// of eight.
pub(crate) const HEADER: usize = 12;

/// Why bytes are no header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Bad {
    /// They end inside it.
    Short,
    /// They never can be one.
    Never(Fault),
}

/// A variable-size integer at the head of `bytes`: its value and its length
/// (RFC 8794, section 4).
pub(crate) fn vint(bytes: &[u8]) -> Result<(u64, usize), Bad> {
    let &first = bytes.first().ok_or(Bad::Short)?;
    let len = first.leading_zeros() as usize + 1;
    if len > 8 {
        return Err(Bad::Never(Fault::Size));
    }
    let rest = bytes.get(1..len).ok_or(Bad::Short)?;
    let head = u64::from(first) & (0xff >> len);
    Ok((
        rest.iter()
            .fold(head, |value, &byte| value << 8 | u64::from(byte)),
        len,
    ))
}

/// The most a variable-size integer of `len` bytes holds: all its bits set.
fn all_ones(len: usize) -> u64 {
    (1 << (7 * len)) - 1
}

/// The id, the size (`None` when it is unknown) and the length of the
/// element header at the head of `bytes`.
pub(crate) fn header(bytes: &[u8]) -> Result<(u32, Option<u64>, usize), Bad> {
    let &first = bytes.first().ok_or(Bad::Short)?;
    // the length first: an id of five bytes is none however few there are
    if first.leading_zeros() > 3 {
        return Err(Bad::Never(Fault::Id));
    }
    let (data, id_len) = vint(bytes)?;
    // section 5: neither all zeros nor all ones, and the shortest form
    if data == 0 || data == all_ones(id_len) || (id_len > 1 && data < all_ones(id_len - 1)) {
        return Err(Bad::Never(Fault::Id));
    }
    let id = bytes[..id_len]
        .iter()
        .fold(0, |id, &byte| id << 8 | u32::from(byte));
    let (size, size_len) = vint(&bytes[id_len..])?;
    let size = (size != all_ones(size_len)).then_some(size);
    Ok((id, size, id_len + size_len))
}

pub(crate) mod id {
    pub const EBML: u32 = 0x1a45_dfa3;
    pub const READ_VERSION: u32 = 0x42f7;
    pub const MAX_ID_LENGTH: u32 = 0x42f2;
    pub const MAX_SIZE_LENGTH: u32 = 0x42f3;
    pub const DOC_TYPE: u32 = 0x4282;
    pub const DOC_TYPE_READ_VERSION: u32 = 0x4285;
    pub const VOID: u32 = 0xec;
    pub const CRC32: u32 = 0xbf;

    pub const SEGMENT: u32 = 0x1853_8067;
    pub const SEEK_HEAD: u32 = 0x114d_9b74;
    pub const SEEK: u32 = 0x4dbb;
    pub const SEEK_ID: u32 = 0x53ab;
    pub const SEEK_POSITION: u32 = 0x53ac;
    pub const INFO: u32 = 0x1549_a966;
    pub const TIMESTAMP_SCALE: u32 = 0x002a_d7b1;
    pub const CUES: u32 = 0x1c53_bb6b;
    pub const ATTACHMENTS: u32 = 0x1941_a469;
    pub const CHAPTERS: u32 = 0x1043_a770;
    pub const TAGS: u32 = 0x1254_c367;

    pub const TRACKS: u32 = 0x1654_ae6b;
    pub const TRACK_ENTRY: u32 = 0xae;
    pub const TRACK_NUMBER: u32 = 0xd7;
    pub const TRACK_UID: u32 = 0x73c5;
    pub const TRACK_TYPE: u32 = 0x83;
    pub const FLAG_ENABLED: u32 = 0xb9;
    pub const FLAG_DEFAULT: u32 = 0x88;
    pub const DEFAULT_DURATION: u32 = 0x0023_e383;
    pub const TRACK_TIMESTAMP_SCALE: u32 = 0x0023_314f;
    pub const NAME: u32 = 0x536e;
    pub const LANGUAGE: u32 = 0x0022_b59c;
    pub const LANGUAGE_BCP47: u32 = 0x0022_b59d;
    pub const CODEC_ID: u32 = 0x86;
    pub const CODEC_PRIVATE: u32 = 0x63a2;
    pub const CODEC_DELAY: u32 = 0x56aa;
    pub const ENCODINGS: u32 = 0x6d80;
    pub const ENCODING: u32 = 0x6240;
    pub const ENCODING_ORDER: u32 = 0x5031;
    pub const ENCODING_SCOPE: u32 = 0x5032;
    pub const ENCODING_TYPE: u32 = 0x5033;
    pub const COMPRESSION: u32 = 0x5034;
    pub const COMP_ALGO: u32 = 0x4254;
    pub const COMP_SETTINGS: u32 = 0x4255;
    pub const ENCRYPTION: u32 = 0x5035;

    pub const CLUSTER: u32 = 0x1f43_b675;
    pub const TIMESTAMP: u32 = 0xe7;
    pub const SILENT_TRACKS: u32 = 0x5854;
    pub const POSITION: u32 = 0xa7;
    pub const PREV_SIZE: u32 = 0xab;
    pub const SIMPLE_BLOCK: u32 = 0xa3;
    pub const ENCRYPTED_BLOCK: u32 = 0xaf;
    pub const BLOCK_GROUP: u32 = 0xa0;
    pub const BLOCK: u32 = 0xa1;
    pub const BLOCK_VIRTUAL: u32 = 0xa2;
    pub const BLOCK_ADDITIONS: u32 = 0x75a1;
    pub const BLOCK_DURATION: u32 = 0x9b;
    pub const REFERENCE_PRIORITY: u32 = 0xfa;
    pub const REFERENCE_BLOCK: u32 = 0xfb;
    pub const REFERENCE_VIRTUAL: u32 = 0xfd;
    pub const REFERENCE_FRAME: u32 = 0xc8;
    pub const CODEC_STATE: u32 = 0xa4;
    pub const DISCARD_PADDING: u32 = 0x75a2;
    pub const SLICES: u32 = 0x8e;
}

/// The elements others are in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Home {
    /// No element: the top of the file.
    Root,
    Ebml,
    Segment,
    SeekHead,
    Seek,
    Info,
    Tracks,
    TrackEntry,
    Encodings,
    Encoding,
    Compression,
    Cluster,
    BlockGroup,
    /// Any of them (`Void`, `CRC-32`).
    Anywhere,
}

/// Where an element belongs, by the paths of RFC 9559, section 5. `None` for
/// an id this reader has no use for, which is passed over wherever it is.
pub(crate) fn home(element: u32) -> Option<Home> {
    Some(match element {
        id::VOID | id::CRC32 => Home::Anywhere,
        id::EBML | id::SEGMENT => Home::Root,
        id::READ_VERSION
        | id::MAX_ID_LENGTH
        | id::MAX_SIZE_LENGTH
        | id::DOC_TYPE
        | id::DOC_TYPE_READ_VERSION => Home::Ebml,
        id::SEEK_HEAD
        | id::INFO
        | id::TRACKS
        | id::CLUSTER
        | id::CUES
        | id::ATTACHMENTS
        | id::CHAPTERS
        | id::TAGS => Home::Segment,
        id::SEEK => Home::SeekHead,
        id::SEEK_ID | id::SEEK_POSITION => Home::Seek,
        id::TIMESTAMP_SCALE => Home::Info,
        id::TRACK_ENTRY => Home::Tracks,
        id::TRACK_NUMBER
        | id::TRACK_UID
        | id::TRACK_TYPE
        | id::FLAG_ENABLED
        | id::FLAG_DEFAULT
        | id::DEFAULT_DURATION
        | id::TRACK_TIMESTAMP_SCALE
        | id::NAME
        | id::LANGUAGE
        | id::LANGUAGE_BCP47
        | id::CODEC_ID
        | id::CODEC_PRIVATE
        | id::CODEC_DELAY
        | id::ENCODINGS => Home::TrackEntry,
        id::ENCODING => Home::Encodings,
        id::ENCODING_ORDER
        | id::ENCODING_SCOPE
        | id::ENCODING_TYPE
        | id::COMPRESSION
        | id::ENCRYPTION => Home::Encoding,
        id::COMP_ALGO | id::COMP_SETTINGS => Home::Compression,
        id::TIMESTAMP
        | id::SILENT_TRACKS
        | id::POSITION
        | id::PREV_SIZE
        | id::SIMPLE_BLOCK
        | id::ENCRYPTED_BLOCK
        | id::BLOCK_GROUP => Home::Cluster,
        id::BLOCK
        | id::BLOCK_VIRTUAL
        | id::BLOCK_ADDITIONS
        | id::BLOCK_DURATION
        | id::REFERENCE_PRIORITY
        | id::REFERENCE_BLOCK
        | id::REFERENCE_VIRTUAL
        | id::REFERENCE_FRAME
        | id::CODEC_STATE
        | id::DISCARD_PADDING
        | id::SLICES => Home::BlockGroup,
        _ => return None,
    })
}

/// An element in memory.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Element<'a> {
    pub id: u32,
    /// Where it begins in the input.
    pub at: u64,
    pub data: &'a [u8],
    /// It is one [`home`] knows, and not the first of its id in its parent.
    /// Whoever reads one that may be there once has to look: taking the last
    /// would let it undo the first.
    pub again: bool,
    /// Where `data` begins in the input.
    data_at: u64,
}

impl<'a> Element<'a> {
    /// The element whose data, `data`, has been read from `data_at`.
    pub fn new(id: u32, at: u64, data_at: u64, data: &'a [u8]) -> Self {
        Self {
            id,
            at,
            data,
            again: false,
            data_at,
        }
    }

    /// Refuses one that is there [`again`](Self::again).
    pub fn once(&self) -> Result<(), Error> {
        if self.again {
            return Err(Error::damaged(self.at, Fault::Repeated));
        }
        Ok(())
    }

    /// The elements in this one, which is a `home`.
    pub fn children(&self, home: Home) -> Children<'a> {
        Children {
            data: self.data,
            at: self.data_at,
            home,
            seen: Vec::new(),
        }
    }

    /// An unsigned integer; `None` when it is empty, which stands for the
    /// default of the element (RFC 8794, section 6.1).
    pub fn uint(&self) -> Result<Option<u64>, Error> {
        uint(self.data).ok_or(Error::damaged(self.at, Fault::Value))
    }

    /// A float of four or eight bytes; `None` when it is empty.
    pub fn float(&self) -> Result<Option<f64>, Error> {
        if self.data.is_empty() {
            Ok(None)
        } else if let Ok(bytes) = self.data.try_into() {
            Ok(Some(f64::from(f32::from_be_bytes(bytes))))
        } else if let Ok(bytes) = self.data.try_into() {
            Ok(Some(f64::from_be_bytes(bytes)))
        } else {
            Err(Error::damaged(self.at, Fault::Value))
        }
    }

    /// A string, which a zero byte may end early (RFC 8794, section 7.4).
    pub fn string(&self) -> String {
        let text = self.data.split(|&byte| byte == 0).next();
        String::from_utf8_lossy(text.unwrap_or_default()).into_owned()
    }
}

/// `Some(None)` for no bytes, `None` for more than eight.
pub(crate) fn uint(data: &[u8]) -> Option<Option<u64>> {
    match data.len() {
        0 => Some(None),
        1..=8 => Some(Some(
            data.iter()
                .fold(0, |value, &byte| value << 8 | u64::from(byte)),
        )),
        _ => None,
    }
}

/// The elements of an element in memory, one after another.
#[derive(Debug, Clone)]
pub(crate) struct Children<'a> {
    data: &'a [u8],
    at: u64,
    home: Home,
    /// The ids that have come, of those of `home`: a few at most.
    seen: Vec<u32>,
}

impl<'a> Iterator for Children<'a> {
    type Item = Result<Element<'a>, Error>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.data.is_empty() {
            return None;
        }
        let element = self.element();
        if element.is_err() {
            self.data = &[];
        }
        Some(element)
    }
}

impl<'a> Children<'a> {
    fn element(&mut self) -> Result<Element<'a>, Error> {
        let at = self.at;
        let fail = |fault| Error::damaged(at, fault);
        let (id, size, len) = header(self.data).map_err(|bad| match bad {
            Bad::Short => fail(Fault::PastParent),
            Bad::Never(fault) => fail(fault),
        })?;
        let known = home(id);
        if known.is_some_and(|home| home != self.home && home != Home::Anywhere) {
            return Err(fail(Fault::Misplaced));
        }
        let size = size.ok_or(fail(Fault::UnknownSize))?;
        let rest = &self.data[len..];
        if size > rest.len() as u64 {
            return Err(fail(Fault::PastParent));
        }
        let (data, rest) = rest.split_at(size as usize);
        let data_at = at + len as u64;
        self.data = rest;
        self.at = data_at + size;
        let mut element = Element::new(id, at, data_at, data);
        if known == Some(self.home) {
            element.again = self.seen.contains(&id);
            if !element.again {
                self.seen.push(id);
            }
        }
        Ok(element)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_variable_size_integer_is_read_at_each_of_its_lengths() {
        for len in 1..=8usize {
            // the value 2 in every length (RFC 8794, table 2), and the most
            let mut two = vec![0u8; len];
            two[len - 1] = 2;
            two[0] |= 0x80 >> (len - 1);
            assert_eq!(vint(&two), Ok((2, len)));
            assert_eq!(vint(&two[..len - 1]), Err(Bad::Short), "{len}");
            let mut most = vec![0xffu8; len];
            most[0] = 0xff >> (len - 1);
            assert_eq!(vint(&most), Ok((all_ones(len), len)));
        }
        assert_eq!(vint(&[]), Err(Bad::Short));
        assert_eq!(vint(&[0; 12]), Err(Bad::Never(Fault::Size)));
    }

    /// Tables 3 and 4 of RFC 8794.
    #[test]
    fn an_id_is_valid_in_its_shortest_form_only() {
        let id = |bytes: &[u8]| header(&[bytes, &[0x80]].concat()).map(|(id, _, _)| id);
        let bad = Err(Bad::Never(Fault::Id));
        for valid in [
            &[0x81][..],
            &[0xbf],
            &[0xfe],
            &[0x40, 0x7f],
            &[0x7f, 0xfe],
            &[0x20, 0x3f, 0xff],
            &[0x3f, 0xff, 0xfe],
            &[0x10, 0x1f, 0xff, 0xff],
            &[0x1f, 0xff, 0xff, 0xfe],
        ] {
            assert!(id(valid).is_ok(), "{valid:x?}");
        }
        for invalid in [
            &[0x80][..],
            &[0xff],
            &[0x40, 0x00],
            &[0x40, 0x01],
            &[0x40, 0x7e],
            &[0x7f, 0xff],
            &[0x20, 0x3f, 0xfe],
            &[0x10, 0x1f, 0xff, 0xfe],
            &[0x08, 0x10, 0x00, 0x00, 0x00],
            &[0x00],
        ] {
            assert_eq!(id(invalid), bad, "{invalid:x?}");
        }
        assert_eq!(id(&[0x1a, 0x45, 0xdf, 0xa3]), Ok(id::EBML));
    }

    #[test]
    fn a_size_of_all_ones_is_unknown_at_every_length() {
        assert_eq!(header(&[0xec, 0xff]), Ok((id::VOID, None, 2)));
        assert_eq!(header(&[0xec, 0xfe]), Ok((id::VOID, Some(126), 2)));
        assert_eq!(header(&[0xec, 0x40, 0x7f]), Ok((id::VOID, Some(127), 3)));
        assert_eq!(header(&[0xec, 0x7f, 0xff]), Ok((id::VOID, None, 3)));
        let mut eight = [0xff; 9];
        eight[..2].copy_from_slice(&[0xec, 0x01]);
        assert_eq!(header(&eight), Ok((id::VOID, None, 9)));
        eight[8] = 0xfe;
        assert_eq!(header(&eight), Ok((id::VOID, Some((1 << 56) - 2), 9)));
    }

    #[test]
    fn numbers_have_the_sizes_the_format_gives_them() {
        fn of(data: &[u8]) -> Element<'_> {
            Element::new(id::TIMESTAMP, 7, 9, data)
        }
        assert_eq!(of(&[]).uint().unwrap(), None);
        assert_eq!(of(&[1, 2]).uint().unwrap(), Some(258));
        assert_eq!(of(&[0xff; 8]).uint().unwrap(), Some(u64::MAX));
        assert!(of(&[0; 9]).uint().is_err());
        assert_eq!(of(&[]).float().unwrap(), None);
        assert_eq!(of(&1.5f32.to_be_bytes()).float().unwrap(), Some(1.5));
        assert_eq!(of(&0.1f64.to_be_bytes()).float().unwrap(), Some(0.1));
        assert!(of(&[0; 5]).float().is_err());
        assert_eq!(of(b"eng\0\0x").string(), "eng");
        assert_eq!(of(b"").string(), "");
    }
}

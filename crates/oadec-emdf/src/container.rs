//! EMDF containers (ETSI TS 102 366 V1.4.1, Annex H) and the Evolution frames that
//! Dolby TrueHD carries in its access-unit extra data.
//!
//! Both flavours share one syntax: a version, a key id, a list of payloads (each with
//! a five-bit id, a configuration block and a byte payload) terminated by payload id 0,
//! and a protection block. They differ only in how the payload sample offset is coded
//! and in what surrounds the container: an E-AC-3 skip field wraps it in a sync word
//! and a byte length, a TrueHD extra-data block wraps it in a reserved nibble and a
//! byte length. Neither wrapper is parsed here.

use core::fmt;

use oadec_bits::reader::VarBitsError;
use oadec_bits::{BitError, BitReader};

/// Which carrier the container came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Flavor {
    /// E-AC-3 EMDF: `smploffst` is eleven bits followed by one reserved bit.
    Emdf,
    /// TrueHD Evolution frame: `smploffst` is a `variable_bits_max(11, 2)` field.
    Evolution,
}

/// Sync word that precedes an EMDF container inside an E-AC-3 skip field.
pub const EMDF_SYNCWORD: u16 = 0x5838;

/// Payload id of object audio metadata (ETSI TS 103 420 table 55).
pub const PAYLOAD_ID_OAMD: u32 = 11;

/// Payload id of joint object coding side information (ETSI TS 103 420 table 55).
pub const PAYLOAD_ID_JOC: u32 = 14;

/// The groups of eleven bits a payload `duration` may take: "a maximum of two
/// groups" (ETSI TS 102 366 V1.4.1, clause H.2.2.3.4).
pub const DURATION_MAX_GROUPS: u32 = 2;

/// Whether a payload id is one the standards define: 1 to 7 (ETSI TS 102 366
/// V1.4.1, clause H.2.2.2.4, Table H.2.3), and 11 and 14 (ETSI TS 103 420
/// V1.2.1, Table 55). 0 ends the payloads and is never a payload's id.
#[must_use]
pub const fn payload_id_is_defined(id: u32) -> bool {
    matches!(id, 1..=7 | PAYLOAD_ID_OAMD | PAYLOAD_ID_JOC)
}

/// Whether a payload id is defined and oadec has no reader for it: 3 to 7
/// (E-AC-3 substream structure, DRC for portable devices, programme
/// language, external data, headphone rendering). oadec reads 1 and 2
/// (`programme`), 11 (`oamd`) and 14 (`joc`).
#[must_use]
pub const fn payload_id_is_unread(id: u32) -> bool {
    matches!(id, 3..=7)
}

/// Errors while reading a container.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ContainerError {
    /// The container ran past the end of its data.
    Bits(BitError),
    /// The syntax was violated.
    Malformed(&'static str),
    /// Every payload is whole and the id 0 that ends them was read, but the
    /// data -- the length an E-AC-3 container declares, the bytes of an
    /// Evolution frame -- ends inside the protection block. The container
    /// is handed back with [`ProtectionStatus::Truncated`] and the words it
    /// could not read left empty, so that a check can say what is wrong; it
    /// is an error, so that nothing takes its payloads for metadata that
    /// was delivered whole (round 7, plan P2).
    ProtectionTruncated(Box<Container>),
}

impl fmt::Display for ContainerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Bits(e) => write!(f, "container truncated: {e}"),
            Self::Malformed(what) => write!(f, "malformed container: {what}"),
            Self::ProtectionTruncated(c) => write!(
                f,
                "container cut inside its protection block, its payloads whole ({})",
                c.payloads.len()
            ),
        }
    }
}

impl std::error::Error for ContainerError {}

impl From<BitError> for ContainerError {
    fn from(e: BitError) -> Self {
        Self::Bits(e)
    }
}

impl From<VarBitsError> for ContainerError {
    fn from(e: VarBitsError) -> Self {
        match e {
            VarBitsError::Bits(e) => Self::Bits(e),
            VarBitsError::Overflow => Self::Malformed("a variable_bits field past 32 bits"),
            VarBitsError::TooManyGroups => {
                Self::Malformed("a variable_bits field asks for a group past its limit")
            }
        }
    }
}

/// `emdf_payload_config()`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PayloadConfig {
    /// Sample offset of the payload relative to the start of the frame / access unit.
    pub sample_offset: Option<u32>,
    /// The reserved bit after `smploffst` was set (EMDF flavour only).
    pub sample_offset_reserved_set: bool,
    /// Payload duration in samples.
    pub duration: Option<u32>,
    /// The groups of eleven bits `duration` took. Clause H.2.2.3.4 of ETSI TS
    /// 102 366 allows two; a field of more is read on.
    pub duration_groups: Option<u32>,
    /// Group id.
    pub group_id: Option<u32>,
    /// Codec-specific data (reserved byte).
    pub codec_data: Option<u8>,
    /// `discard_unknown_payload`.
    pub discard_unknown_payload: bool,
    /// `payload_frame_aligned` (only present when no sample offset was given).
    pub payload_frame_aligned: Option<bool>,
    /// `create_duplicate`.
    pub create_duplicate: Option<bool>,
    /// `remove_duplicate`.
    pub remove_duplicate: Option<bool>,
    /// `priority`.
    pub priority: Option<u8>,
    /// `proc_allowed`.
    pub proc_allowed: Option<u8>,
}

/// One payload of a container.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Payload {
    /// `emdf_payload_id` (11 = OAMD, 14 = JOC).
    pub id: u32,
    /// Configuration block.
    pub config: PayloadConfig,
    /// Payload bytes.
    pub data: Vec<u8>,
    /// Bit offset of the first payload byte in the buffer the container was
    /// parsed from, wrapper included. A container sits byte-aligned inside a
    /// skip field but its payloads do not, so a tool that wants to rewrite a
    /// field in one needs this to find it.
    pub data_bit: usize,
}

/// What can be said of a container's protection words without a key.
///
/// The words are never checked: how they are computed is implementation
/// dependent (ETSI TS 102 366 V1.4.1, clauses H.2.2.4.3 and H.2.2.4.4) and
/// the key is not public. What is told apart is how the words stand in the
/// syntax.
///
/// A container that opens is [`ProtectionStatus::NotChecked`] or
/// [`ProtectionStatus::ReservedLength`]; one whose protection is cut does
/// not open, and the container in its
/// [`ContainerError::ProtectionTruncated`] is [`ProtectionStatus::Truncated`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ProtectionStatus {
    /// The words are whole where the syntax puts them; they are not checked.
    #[default]
    NotChecked,
    /// `protection_length_primary` is coded 00, which Table H.2.5 reserves,
    /// and is read as no primary word.
    ReservedLength,
    /// The data ends inside the protection block, after every payload was
    /// read whole.
    Truncated,
}

/// `emdf_protection()`.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct Protection {
    /// Primary protection word (0, 1, 4 or 16 bytes).
    pub primary: Vec<u8>,
    /// Secondary protection word (0, 1, 4 or 16 bytes).
    pub secondary: Vec<u8>,
    /// Bit offset of the primary word relative to the start of the container.
    pub bits_offset: usize,
    /// `protection_length_primary` as coded: 1, 2 and 3 are 8, 32 and 128 bits;
    /// 0 is reserved (ETSI TS 102 366 V1.4.1, clause H.2.2.4.1, Table H.2.5)
    /// and read as no word.
    pub primary_code: u8,
    /// `protection_length_secondary` as coded: 0 is no word, 1, 2 and 3 are 8,
    /// 32 and 128 bits (Table H.2.6).
    pub secondary_code: u8,
    /// How the words stand in the syntax; they are never checked.
    pub status: ProtectionStatus,
}

/// The fields as a derived `Debug` writes them, `status` left out: `emdf
/// --dump` prints a container's protection with it, and what it prints is
/// what it printed before the field was added (round 7, decision K16).
impl fmt::Debug for Protection {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Protection")
            .field("primary", &self.primary)
            .field("secondary", &self.secondary)
            .field("bits_offset", &self.bits_offset)
            .field("primary_code", &self.primary_code)
            .field("secondary_code", &self.secondary_code)
            .finish()
    }
}

/// A parsed container.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Container {
    /// `emdf_version` / `evo_version`.
    pub version: u32,
    /// `key_id`.
    pub key_id: u32,
    /// Payloads in stream order (the terminating id 0 is not included).
    pub payloads: Vec<Payload>,
    /// Protection block.
    pub protection: Protection,
    /// Number of bits consumed from the reader.
    pub len_bits: usize,
    /// A bit between the end of the syntax and the byte the declared length
    /// names is not zero (ETSI TS 102 366 clause H.2.2.1.2). Only
    /// [`parse_emdf_with_sync`] knows the length, so only it says so; every
    /// other parse leaves this `false`.
    pub fill_nonzero: bool,
}

impl Container {
    /// Payloads with the given id.
    pub fn payloads_with_id(&self, id: u32) -> impl Iterator<Item = &Payload> {
        self.payloads.iter().filter(move |p| p.id == id)
    }
}

const PROTECTION_SIZES: [usize; 4] = [0, 1, 4, 16];

fn read_variable(reader: &mut BitReader<'_>, n: u32) -> Result<u32, ContainerError> {
    // Bounded so that a corrupt stream cannot spin: sixteen groups is far beyond any
    // legal value for the two- and three-bit escapes and covers 32 bits for n = 8.
    // A field that asks for more, or whose value does not fit in 32 bits, is a
    // broken container, not a value cut or wrapped to fit.
    Ok(reader.read_variable_bits_checked(n, 16)?)
}

/// `value + escape`, the escapes of the version, the key and the payload id
/// (clause H.2.1.2.0); a sum past 32 bits is a broken container.
fn escaped(value: u32, escape: u32) -> Result<u32, ContainerError> {
    value
        .checked_add(escape)
        .ok_or(ContainerError::Malformed("an escaped field past 32 bits"))
}

fn read_config(
    reader: &mut BitReader<'_>,
    flavor: Flavor,
) -> Result<PayloadConfig, ContainerError> {
    let mut config = PayloadConfig::default();

    if reader.read_bool()? {
        match flavor {
            Flavor::Emdf => {
                config.sample_offset = Some(reader.read(11)?);
                config.sample_offset_reserved_set = reader.read_bool()?;
            }
            Flavor::Evolution => {
                config.sample_offset = Some(reader.read_variable_bits_checked(11, 2)?);
            }
        }
    }
    if reader.read_bool()? {
        let at = reader.position();
        config.duration = Some(read_variable(reader, 11)?);
        // every group is eleven bits and its read_more bit
        config.duration_groups = Some(((reader.position() - at) / 12) as u32);
    }
    if reader.read_bool()? {
        config.group_id = Some(read_variable(reader, 2)?);
    }
    if reader.read_bool()? {
        config.codec_data = Some(reader.read(8)? as u8);
    }
    config.discard_unknown_payload = reader.read_bool()?;
    if !config.discard_unknown_payload {
        let mut frame_aligned = false;
        if config.sample_offset.is_none() {
            frame_aligned = reader.read_bool()?;
            config.payload_frame_aligned = Some(frame_aligned);
            if frame_aligned {
                config.create_duplicate = Some(reader.read_bool()?);
                config.remove_duplicate = Some(reader.read_bool()?);
            }
        }
        if config.sample_offset.is_some() || frame_aligned {
            config.priority = Some(reader.read(5)? as u8);
            config.proc_allowed = Some(reader.read(2)? as u8);
        }
    }
    Ok(config)
}

/// Parses a container starting at the reader position (after any sync/length
/// wrapper). The reader is left after the protection block.
///
/// The data the reader holds is the container's: a container whose data
/// ends inside its protection block, every payload before it whole, is
/// [`ContainerError::ProtectionTruncated`]; one that ends sooner is broken
/// as it always was.
pub fn parse(reader: &mut BitReader<'_>, flavor: Flavor) -> Result<Container, ContainerError> {
    let start = reader.position();
    let bytes = reader.data();
    let mut payloads = Vec::new();
    let (version, key_id) = read_payloads(reader, flavor, |id, config, data_bit, size| {
        payloads.push(Payload {
            id,
            config,
            data: whole_bytes(bytes, data_bit, size),
            data_bit,
        });
    })?;

    let mut container = Container {
        version,
        key_id,
        payloads,
        protection: Protection::default(),
        len_bits: 0,
        fill_nonzero: false,
    };
    match read_protection(reader, start) {
        Ok(protection) => {
            container.protection = protection;
            container.len_bits = reader.position() - start;
            Ok(container)
        }
        // the payloads are whole: say that what is cut is the protection
        Err(cut) => {
            container.protection = cut;
            container.len_bits = reader.position() - start;
            Err(ContainerError::ProtectionTruncated(Box::new(container)))
        }
    }
}

/// The container up to its protection block: gives `each` payload with where
/// its bytes begin and how many they are, and returns the version and the key
/// id.
fn read_payloads(
    reader: &mut BitReader<'_>,
    flavor: Flavor,
    mut each: impl FnMut(u32, PayloadConfig, usize, usize),
) -> Result<(u32, u32), ContainerError> {
    let mut version = reader.read(2)?;
    if version == 3 {
        version = escaped(version, read_variable(reader, 2)?)?;
    }
    let mut key_id = reader.read(3)?;
    if key_id == 7 {
        key_id = escaped(key_id, read_variable(reader, 3)?)?;
    }

    loop {
        let mut id = reader.read(5)?;
        if id == 0 {
            break;
        }
        if id == 0x1F {
            id = escaped(id, read_variable(reader, 5)?)?;
        }
        let config = read_config(reader, flavor)?;
        let size = read_variable(reader, 8)? as usize;
        if size > reader.remaining() / 8 {
            return Err(ContainerError::Malformed(
                "payload size exceeds the container",
            ));
        }
        let data_bit = reader.position();
        reader.skip(8 * size)?;
        each(id, config, data_bit, size);
    }
    Ok((version, key_id))
}

/// `emdf_protection()` (clause H.2.1.4), or, where the data ends inside it,
/// what of it was read: the two codes and where the words begin, as far as
/// the data holds them, and no word.
fn read_protection(reader: &mut BitReader<'_>, start: usize) -> Result<Protection, Protection> {
    let mut cut = Protection {
        status: ProtectionStatus::Truncated,
        ..Protection::default()
    };
    let Ok(primary_code) = reader.read(2).map(|c| c as u8) else {
        cut.bits_offset = reader.position() - start;
        return Err(cut);
    };
    cut.primary_code = primary_code;
    let Ok(secondary_code) = reader.read(2).map(|c| c as u8) else {
        cut.bits_offset = reader.position() - start;
        return Err(cut);
    };
    cut.secondary_code = secondary_code;
    let primary_len = PROTECTION_SIZES[usize::from(primary_code)];
    let secondary_len = PROTECTION_SIZES[usize::from(secondary_code)];
    let bits_offset = reader.position() - start;
    cut.bits_offset = bits_offset;
    let mut primary = Vec::with_capacity(primary_len);
    for _ in 0..primary_len {
        let Ok(byte) = reader.read(8) else {
            return Err(cut);
        };
        primary.push(byte as u8);
    }
    let mut secondary = Vec::with_capacity(secondary_len);
    for _ in 0..secondary_len {
        let Ok(byte) = reader.read(8) else {
            return Err(cut);
        };
        secondary.push(byte as u8);
    }
    Ok(Protection {
        primary,
        secondary,
        bits_offset,
        primary_code,
        secondary_code,
        status: if primary_code == 0 {
            ProtectionStatus::ReservedLength
        } else {
            ProtectionStatus::NotChecked
        },
    })
}

/// Parses an Evolution frame (the bytes named by a TrueHD extra-data block).
pub fn parse_evolution(bytes: &[u8]) -> Result<Container, ContainerError> {
    let mut reader = BitReader::new(bytes);
    parse(&mut reader, Flavor::Evolution)
}

/// The bytes of a frame's skip fields, end to end: the run a walk for
/// containers reads.
#[must_use]
pub fn joined(skip_fields: &[Vec<u8>]) -> Vec<u8> {
    let mut data = Vec::with_capacity(skip_fields.iter().map(Vec::len).sum());
    for field in skip_fields {
        data.extend_from_slice(field);
    }
    data
}

/// The `size` bytes that begin at bit `at` of `data`, which has them.
fn whole_bytes(data: &[u8], at: usize, size: usize) -> Vec<u8> {
    let (from, shift) = (at / 8, at % 8);
    if shift == 0 {
        return data[from..from + size].to_vec();
    }
    data[from..=from + size]
        .windows(2)
        .map(|pair| pair[0] << shift | pair[1] >> (8 - shift))
        .collect()
}

/// Every place in `data` where the EMDF sync word stands, in order, with the
/// container that opens there or the reason none does.
///
/// A frame carries one container (TS 103 420 clause 8.2), but its payloads
/// and the fill after it may hold the sync word by chance, so a place where
/// none opens is not by itself a broken container: what it means is for the
/// caller, which knows whether a container opened before it.
///
/// A container that opens is stepped over by the length it declares, so a
/// payload is never searched for a sync word, whatever it carries. That
/// length counts neither the sync word nor itself, so the walk goes on four
/// bytes before the end of the container, in the last bytes of its
/// protection.
///
/// Every walk over skip fields is this one: the pass of `verify`, both
/// decodes, the walks of `emdf` and `oamd`, and the tools that rewrite a
/// field of a payload. They were six loops that agreed.
#[must_use]
pub fn candidates(data: &[u8]) -> Candidates<'_> {
    Candidates { data, pos: 0 }
}

/// The walk of [`candidates`].
#[derive(Debug, Clone)]
pub struct Candidates<'a> {
    data: &'a [u8],
    pos: usize,
}

impl Iterator for Candidates<'_> {
    /// Where the sync word stands, and the container with the length it
    /// declares, as [`parse_emdf_with_sync`] gives them.
    type Item = (usize, Result<(Container, usize), ContainerError>);

    fn next(&mut self) -> Option<Self::Item> {
        let sync = EMDF_SYNCWORD.to_be_bytes();
        // a sync word and a length are the least a container is
        while self.pos + 4 <= self.data.len() {
            let at = self.pos;
            if self.data[at..at + 2] != sync {
                self.pos += 1;
                continue;
            }
            let read = parse_emdf_with_sync(&self.data[at..]);
            self.pos += match &read {
                Ok((_, declared)) => (*declared).max(4),
                Err(_) => 1,
            };
            return Some((at, read));
        }
        None
    }
}

/// How many bytes of a payload [`first_bytes`] gives.
pub const FIRST_BYTES: usize = 32;

/// The id and the first bytes of every payload in the containers of `data`,
/// nothing of them kept: for a look at each frame of a stream. False where a
/// sync word opens no container, and [`candidates`] is to say what is there.
pub fn first_bytes(data: &[u8], mut each: impl FnMut(u32, &[u8])) -> bool {
    let sync = EMDF_SYNCWORD.to_be_bytes();
    let mut at = 0;
    while at + 4 <= data.len() {
        if data[at..at + 2] != sync {
            at += 1;
            continue;
        }
        let length = usize::from(u16::from_be_bytes([data[at + 2], data[at + 3]]));
        let Some(bytes) = data.get(at + 4..at + 4 + length) else {
            return false;
        };
        let mut reader = BitReader::new(bytes);
        let read = read_payloads(&mut reader, Flavor::Emdf, |id, _, data_bit, size| {
            let mut first = [0; FIRST_BYTES];
            let first = &mut first[..size.min(FIRST_BYTES)];
            let mut payload = BitReader::new(bytes);
            if payload.skip(data_bit).is_ok() {
                for byte in &mut *first {
                    *byte = payload.read(8).unwrap_or(0) as u8;
                }
            }
            each(id, first);
        });
        let closed = read.is_ok() && skip_protection(&mut reader).is_ok();
        if !closed || reader.position().div_ceil(8) != length {
            return false;
        }
        at += length.max(4);
    }
    true
}

/// Passes `emdf_protection()`, as [`read_protection`] reads it.
fn skip_protection(reader: &mut BitReader<'_>) -> Result<(), ContainerError> {
    let sizes = [reader.read(2)?, reader.read(2)?].map(|code| PROTECTION_SIZES[code as usize]);
    Ok(reader.skip(8 * (sizes[0] + sizes[1]))?)
}

/// Parses an EMDF container that starts with its sync word and byte length (the form
/// found in an E-AC-3 skip field). Returns the container and the number of bytes the
/// wrapper declared.
///
/// The declared length must be the bytes the container's syntax takes, which is what
/// every stream measured writes (23 389 containers in 26 files). A walk steps over a
/// container by that length, so a length that disagrees would make it skip the next
/// container or search inside this one; such a container is refused, not opened as
/// if the length were right.
///
/// The container is read from the bytes its length declares and no further: a
/// length that ends inside the protection block, every payload before it whole,
/// is [`ContainerError::ProtectionTruncated`] (round 7, decision K12), and one
/// that ends sooner is broken. The bits that fill the last byte are looked at
/// and said in [`Container::fill_nonzero`]. Payload and word offsets are from
/// the start of `bytes`, as they were.
pub fn parse_emdf_with_sync(bytes: &[u8]) -> Result<(Container, usize), ContainerError> {
    let mut reader = BitReader::new(bytes);
    if reader.read(16)? != u32::from(EMDF_SYNCWORD) {
        return Err(ContainerError::Malformed("missing EMDF sync word"));
    }
    let length = reader.read(16)? as usize;
    if length * 8 > reader.remaining() {
        return Err(ContainerError::Malformed(
            "EMDF container length exceeds the data",
        ));
    }
    // the same bytes, ending where the container's length says it ends
    let mut reader = BitReader::new(&bytes[..4 + length]);
    reader.skip(32)?;
    let mut container = parse(&mut reader, Flavor::Emdf)?;
    if container.len_bits.div_ceil(8) != length {
        return Err(ContainerError::Malformed(
            "EMDF container length disagrees with its syntax",
        ));
    }
    let fill = reader.remaining() as u32;
    container.fill_nonzero = fill > 0 && reader.read(fill)? != 0;
    Ok((container, length))
}

/// A field of `emdf_payload_config()` that table 56 fixes.
#[derive(Debug, Clone, Copy)]
enum ConfigField {
    Duratione,
    Groupide,
    CodecDatae,
    DiscardUnknownPayload,
    CreateDuplicate,
    RemoveDuplicate,
    Priority,
    ProcAllowed,
}

impl ConfigField {
    /// The value the syntax carried, or `None` when it did not carry the field.
    fn value(self, cfg: &PayloadConfig) -> Option<u32> {
        match self {
            Self::Duratione => Some(u32::from(cfg.duration.is_some())),
            Self::Groupide => Some(u32::from(cfg.group_id.is_some())),
            Self::CodecDatae => Some(u32::from(cfg.codec_data.is_some())),
            Self::DiscardUnknownPayload => Some(u32::from(cfg.discard_unknown_payload)),
            Self::CreateDuplicate => cfg.create_duplicate.map(u32::from),
            Self::RemoveDuplicate => cfg.remove_duplicate.map(u32::from),
            Self::Priority => cfg.priority.map(u32::from),
            Self::ProcAllowed => cfg.proc_allowed.map(u32::from),
        }
    }
}

/// One row of table 56: the field, the value the table requires, and the line
/// a violation is reported with.
type Rule = (ConfigField, u32, &'static str);

/// ETSI TS 103 420 V1.2.1 clause 8.2, table 56 "Payload configuration data", as
/// far as it is enforced. The table prints nine rows, one value column for the
/// OAMD and the JOC payload alike: `duratione` 0, `groupide` 1, `groupid`
/// "equal for OAMD payload and JOC payload", `codecdatae` 1,
/// `discard_unknown_payload` 0, `create_duplicate` 0, `remove_duplicate` 0,
/// `priority` 0, `proc_allowed` 0.
///
/// One row is not in this list: `groupid` relates the two payloads, so
/// [`table_56_group_violation`] checks it on the container.
///
/// `codecdatae` is in it, pinned to 0 and not to the 1 the table prints. Clause
/// H.2.2.3.7 of ETSI TS 102 366 V1.4.1, which the table cites, says the field
/// "shall be set to '0'" for payload configuration data that conforms to Annex
/// H, and every OAMD and JOC payload measured carries 0 (the committed fixture,
/// sixteen clips and eleven whole JOC streams of the corpus, 2,1 million
/// frames). A payload that carries the byte is reported against the clause,
/// which the line names.
///
/// `create_duplicate` and `remove_duplicate` exist only when
/// `payload_frame_aligned` is 1, and `priority` and `proc_allowed` only when it
/// is 1 or a sample offset is given; a field the syntax did not carry is not a
/// violation.
const TABLE_56_RULES: [Rule; 8] = [
    (
        ConfigField::Duratione,
        0,
        "duratione is 1, Table 56 requires 0",
    ),
    (
        ConfigField::Groupide,
        1,
        "groupide is 0, Table 56 requires 1",
    ),
    (
        ConfigField::CodecDatae,
        0,
        "codecdatae is 1, clause H.2.2.3.7 of TS 102 366 requires 0",
    ),
    (
        ConfigField::DiscardUnknownPayload,
        0,
        "discard_unknown_payload is 1, Table 56 requires 0",
    ),
    (
        ConfigField::CreateDuplicate,
        0,
        "create_duplicate is 1, Table 56 requires 0",
    ),
    (
        ConfigField::RemoveDuplicate,
        0,
        "remove_duplicate is 1, Table 56 requires 0",
    ),
    (
        ConfigField::Priority,
        0,
        "priority is not 0, Table 56 requires 0",
    ),
    (
        ConfigField::ProcAllowed,
        0,
        "proc_allowed is not 0, Table 56 requires 0",
    ),
];

/// Table 56 by payload id: both payloads of table 55 share its one column.
const TABLE_56: [(u32, &[Rule]); 2] = [
    (PAYLOAD_ID_OAMD, &TABLE_56_RULES),
    (PAYLOAD_ID_JOC, &TABLE_56_RULES),
];

/// The table 56 requirements (ETSI TS 103 420 clause 8.2) that the
/// configuration of a payload with id `id` breaks, one line each. Empty for a
/// payload the table does not cover.
#[must_use]
pub fn table_56_violations(id: u32, cfg: &PayloadConfig) -> Vec<&'static str> {
    TABLE_56
        .iter()
        .filter(|(payload, _)| *payload == id)
        .flat_map(|(_, rules)| rules.iter())
        .filter(|(field, required, _)| field.value(cfg).is_some_and(|v| v != *required))
        .map(|&(_, _, violation)| violation)
        .collect()
}

/// Table 56's `groupid` row: the OAMD and the JOC payload of a container carry
/// the same group id. `None` when they do, or when the container does not hold
/// both.
#[must_use]
pub fn table_56_group_violation(container: &Container) -> Option<&'static str> {
    let oamd = container.payloads_with_id(PAYLOAD_ID_OAMD).next()?;
    let joc = container.payloads_with_id(PAYLOAD_ID_JOC).next()?;
    (oamd.config.group_id != joc.config.group_id)
        .then_some("groupid of the OAMD and JOC payloads differ, Table 56 requires them equal")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Minimal MSB-first bit writer for building test vectors.
    #[derive(Default)]
    pub(crate) struct BitWriter {
        pub bytes: Vec<u8>,
        pub len: usize,
    }

    impl BitWriter {
        pub fn push(&mut self, n: usize, value: u64) {
            for i in (0..n).rev() {
                if self.len.is_multiple_of(8) {
                    self.bytes.push(0);
                }
                if (value >> i) & 1 == 1 {
                    let last = self.bytes.len() - 1;
                    self.bytes[last] |= 0x80 >> (self.len % 8);
                }
                self.len += 1;
            }
        }

        pub fn push_bytes(&mut self, data: &[u8]) {
            for &b in data {
                self.push(8, u64::from(b));
            }
        }
    }

    fn oamd_like_frame(flavor: Flavor) -> Vec<u8> {
        let mut w = BitWriter::default();
        w.push(2, 0); // version
        w.push(3, 0); // key_id
        // payload 11 with a sample offset of 5 and priority/proc_allowed
        w.push(5, 11);
        w.push(1, 1); // smploffste
        w.push(11, 5);
        w.push(1, 0); // reserved / no more groups
        w.push(1, 0); // duratione
        w.push(1, 0); // groupide
        w.push(1, 0); // codecdatae
        w.push(1, 0); // discard_unknown_payload
        w.push(5, 3); // priority
        w.push(2, 1); // proc_allowed
        w.push(8, 3); // size = 3, no continuation
        w.push(1, 0);
        w.push_bytes(&[0xAA, 0xBB, 0xCC]);
        // payload 14, frame aligned, size 300 needs two variable-bits groups
        w.push(5, 14);
        w.push(1, 0); // no smploffst
        w.push(1, 0);
        w.push(1, 0);
        w.push(1, 0);
        w.push(1, 0); // discard_unknown_payload = 0
        w.push(1, 1); // payload_frame_aligned
        w.push(1, 0); // create_duplicate
        w.push(1, 1); // remove_duplicate
        w.push(5, 0); // priority
        w.push(2, 0); // proc_allowed
        w.push(8, 0); // ((0 + 1) << 8) + 44 = 300
        w.push(1, 1);
        w.push(8, 44);
        w.push(1, 0);
        for i in 0..300u32 {
            w.push(8, u64::from(i & 0xFF));
        }
        w.push(5, 0); // end of payloads
        w.push(2, 1); // primary protection: 1 byte
        w.push(2, 0);
        w.push(8, 0x5A);
        let _ = flavor;
        w.bytes
    }

    #[test]
    fn whole_bytes_are_those_a_reader_gives_from_any_bit() {
        let data: Vec<u8> = (0..40u8).map(|i| i.wrapping_mul(97) ^ 0x5A).collect();
        for at in 0..24 {
            for size in 0..=(data.len() * 8 - at) / 8 {
                let mut reader = BitReader::new(&data);
                reader.skip(at).unwrap();
                let read: Vec<u8> = (0..size).map(|_| reader.read(8).unwrap() as u8).collect();
                assert_eq!(whole_bytes(&data, at, size), read, "{size} from {at}");
            }
        }
    }

    #[test]
    fn parses_two_payloads_and_protection() {
        let bytes = oamd_like_frame(Flavor::Evolution);
        let c = parse_evolution(&bytes).unwrap();
        assert_eq!(c.version, 0);
        assert_eq!(c.key_id, 0);
        assert_eq!(c.payloads.len(), 2);
        let p0 = &c.payloads[0];
        assert_eq!(p0.id, PAYLOAD_ID_OAMD);
        assert_eq!(p0.config.sample_offset, Some(5));
        assert_eq!(p0.config.priority, Some(3));
        assert_eq!(p0.config.proc_allowed, Some(1));
        assert_eq!(p0.data, vec![0xAA, 0xBB, 0xCC]);
        let p1 = &c.payloads[1];
        assert_eq!(p1.id, PAYLOAD_ID_JOC);
        assert_eq!(p1.config.payload_frame_aligned, Some(true));
        assert_eq!(p1.config.create_duplicate, Some(false));
        assert_eq!(p1.config.remove_duplicate, Some(true));
        assert_eq!(p1.data.len(), 300);
        assert_eq!(p1.data[299], (299 & 0xFF) as u8);
        assert_eq!(c.protection.primary, vec![0x5A]);
        assert!(c.protection.secondary.is_empty());
        assert_eq!(c.payloads_with_id(PAYLOAD_ID_JOC).count(), 1);
    }

    #[test]
    fn emdf_flavour_reads_the_reserved_bit_and_the_sync_wrapper() {
        let mut w = BitWriter::default();
        w.push(16, u64::from(EMDF_SYNCWORD));
        let body = {
            let mut b = BitWriter::default();
            b.push(2, 0);
            b.push(3, 0);
            b.push(5, 11);
            b.push(1, 1);
            b.push(11, 1023);
            b.push(1, 1); // reserved bit set (EMDF) — must be reported, not consumed as a group
            b.push(1, 0);
            b.push(1, 0);
            b.push(1, 0);
            b.push(1, 1); // discard_unknown_payload
            b.push(8, 1);
            b.push(1, 0);
            b.push(8, 0xEE);
            b.push(5, 0);
            b.push(4, 0);
            while b.len % 8 != 0 {
                b.push(1, 0);
            }
            b.bytes
        };
        w.push(16, body.len() as u64);
        w.push_bytes(&body);
        let (c, len) = parse_emdf_with_sync(&w.bytes).unwrap();
        assert_eq!(len, body.len());
        assert_eq!(c.payloads[0].config.sample_offset, Some(1023));
        assert!(c.payloads[0].config.sample_offset_reserved_set);
        assert!(c.payloads[0].config.discard_unknown_payload);
        assert_eq!(c.payloads[0].data, vec![0xEE]);
    }

    /// `emdf_container_length` is the length of the container, and on every
    /// stream measured it is exactly the bytes the syntax takes: 23 389
    /// containers in 26 files. The length was refused only when it ran past
    /// the data, so a wrong one opened as if it were right, and a walk that
    /// steps over a container by its declared length could skip the next one
    /// or search inside this one.
    ///
    /// Since round 7 the container is read from the bytes its length declares
    /// and no further (decision K12). The body below takes 53 bits: its one
    /// payload ends at bit 44, the id 0 that ends the payloads at 49, and the
    /// codes of its protection take the last 4. A length one byte short, 48
    /// bits, ends inside that id: the container runs past its data, as one
    /// that is cut does, before its protection is reached. A length one byte
    /// long is refused as it was.
    #[test]
    fn a_declared_length_that_disagrees_with_the_syntax_is_refused() {
        let body = {
            let mut b = BitWriter::default();
            b.push(2, 0);
            b.push(3, 0);
            b.push(5, 11);
            b.push(1, 1);
            b.push(11, 1023);
            b.push(1, 1);
            b.push(1, 0);
            b.push(1, 0);
            b.push(1, 0);
            b.push(1, 1);
            b.push(8, 1);
            b.push(1, 0);
            b.push(8, 0xEE);
            b.push(5, 0);
            b.push(4, 0);
            while b.len % 8 != 0 {
                b.push(1, 0);
            }
            b.bytes
        };
        let wrap = |declared: usize, extra: usize| {
            let mut w = BitWriter::default();
            w.push(16, u64::from(EMDF_SYNCWORD));
            w.push(16, declared as u64);
            w.push_bytes(&body);
            w.push_bytes(&vec![0u8; extra]);
            w.bytes
        };
        let (_, len) =
            parse_emdf_with_sync(&wrap(body.len(), 0)).expect("the declared length is right");
        assert_eq!(len, body.len());
        let short = parse_emdf_with_sync(&wrap(body.len() - 1, 0));
        assert!(
            matches!(short, Err(ContainerError::Bits(_))),
            "one byte short: {short:?}"
        );
        let (declared, extra) = (body.len() + 1, 1);
        assert!(
            matches!(
                parse_emdf_with_sync(&wrap(declared, extra)),
                Err(ContainerError::Malformed(_))
            ),
            "{declared} bytes declared for a container of {}",
            body.len()
        );
    }

    /// A container as it stands in a skip field, with one payload of the
    /// bytes given, which begin on a byte of the container, and an 8-bit
    /// protection word; `tail` is the last byte, of which the first bit ends
    /// the word and the rest is fill.
    fn wrapped(payload: &[u8], tail: u8) -> Vec<u8> {
        let mut body = BitWriter::default();
        body.push(2, 0); // version
        body.push(3, 0); // key_id
        body.push(5, 11); // a payload
        body.push(4, 0); // no sample offset, duration, group id or codec data
        body.push(1, 1); // discard_unknown_payload: nothing else in the config
        body.push(8, payload.len() as u64);
        body.push(1, 0);
        assert_eq!(body.len, 24, "the payload begins on a byte");
        body.push_bytes(payload);
        body.push(5, 0); // the end of the payloads
        body.push(2, 1); // a primary word of 8 bits
        body.push(2, 0); // no secondary word
        body.push(7, 0x58); // the first seven bits of the word: the byte reads 0x58
        body.push(8, u64::from(tail));
        assert_eq!(body.len % 8, 0);
        let mut w = BitWriter::default();
        w.push(16, u64::from(EMDF_SYNCWORD));
        w.push(16, body.bytes.len() as u64);
        w.push_bytes(&body.bytes);
        w.bytes
    }

    fn opened(data: &[u8]) -> Vec<(usize, bool)> {
        candidates(data).map(|(at, c)| (at, c.is_ok())).collect()
    }

    /// The walk hands out every place the sync word stands, in order, with
    /// what opens there: a sync word that is no container, a container, a
    /// second one behind it, and nothing for bytes that cannot hold the
    /// least a container is.
    #[test]
    fn the_walk_names_every_sync_word_and_what_opens_there() {
        let first = wrapped(&[1, 2, 3], 0);
        let second = wrapped(&[], 0);
        let mut data = vec![0x00, 0x58, 0x00];
        // a sync word whose length runs past the data
        data.extend([0x58, 0x38, 0xff, 0xff]);
        let at_first = data.len();
        data.extend(&first);
        data.push(0x00);
        let at_second = data.len();
        data.extend(&second);
        // a sync word with nothing behind it to be a length
        data.extend([0x58, 0x38, 0x00]);
        assert_eq!(
            opened(&data),
            [(3, false), (at_first, true), (at_second, true)]
        );
        let mut walk = candidates(&data);
        assert!(matches!(
            walk.next(),
            Some((3, Err(ContainerError::Malformed(_))))
        ));
        let (_, read) = walk.next().unwrap();
        let (container, declared) = read.unwrap();
        assert_eq!(declared + 4, first.len());
        assert_eq!(container.payloads[0].data, [1, 2, 3]);
        // nothing at all, and less than a sync word and a length
        assert_eq!(opened(&[]), []);
        assert_eq!(opened(&[0x58, 0x38, 0x00]), []);
        assert_eq!(opened(&joined(&[])), []);
    }

    /// The look at the first bytes says what the walk says, or that it is to
    /// be asked: of two containers, and of each byte of them damaged or cut.
    #[test]
    fn the_first_bytes_are_those_of_the_walk() {
        let long: Vec<u8> = (0..40).collect();
        let mut whole = wrapped(&long, 0);
        whole.extend([0; 3]);
        whole.extend(wrapped(&[7, 7], 0));
        let looked = |data: &[u8]| {
            let mut seen = Vec::new();
            first_bytes(data, |id, first| seen.push((id, first.to_vec()))).then_some(seen)
        };
        let walked = |data: &[u8]| {
            let mut seen = Vec::new();
            for (_, read) in candidates(data) {
                for p in read.ok()?.0.payloads {
                    seen.push((p.id, p.data[..p.data.len().min(FIRST_BYTES)].to_vec()));
                }
            }
            Some(seen)
        };
        let seen = looked(&whole).expect("both open");
        assert_eq!(seen.len(), 2);
        assert_eq!(seen[0].1, long[..FIRST_BYTES]);
        let (mut open, mut shut) = (0, 0);
        let mut check = |data: &[u8]| {
            let seen = looked(data);
            assert_eq!(seen, walked(data), "{data:x?}");
            *(if seen.is_some() { &mut open } else { &mut shut }) += 1;
        };
        check(&[]);
        for end in 0..=whole.len() {
            check(&whole[..end]);
        }
        for at in 0..whole.len() {
            for value in 0..=255 {
                let mut data = whole.clone();
                data[at] = value;
                check(&data);
            }
        }
        assert!(open > 100 && shut > 100, "{open} and {shut}");
    }

    /// A payload is not searched: a container whose payload is the bytes of
    /// another container is one container.
    #[test]
    fn the_walk_does_not_search_a_payload() {
        let inner = wrapped(&[9], 0);
        let outer = wrapped(&inner, 0);
        // the inner one stands whole in the outer one's bytes
        let at_inner = outer
            .windows(inner.len())
            .position(|w| w == inner)
            .expect("the payload is on a byte");
        assert_eq!(opened(&outer[at_inner..]), [(0, true)]);
        assert_eq!(opened(&outer), [(0, true)]);
        let mut data = outer.clone();
        data.extend(&inner);
        assert_eq!(opened(&data), [(0, true), (outer.len(), true)]);
    }

    /// The length a container declares counts neither the sync word nor
    /// itself, and the walk steps by it: it goes on four bytes before the end
    /// of the container. A sync word in the last two bytes of one is met
    /// again, and opens nothing.
    #[test]
    fn the_walk_goes_on_four_bytes_before_the_end_of_a_container() {
        // the word ends 0x58 and the fill is 0x38
        let mut data = wrapped(&[], 0x38);
        let end = data.len();
        assert_eq!(data[end - 2..], [0x58, 0x38]);
        data.extend([0x00, 0x00]);
        assert_eq!(opened(&data), [(0, true), (end - 2, false)]);
        // one byte earlier and it is behind the walk
        let mut earlier = wrapped(&[0x58, 0x38], 0);
        earlier.extend([0x00, 0x00]);
        assert_eq!(opened(&earlier), [(0, true)]);
    }

    /// The skip fields of a frame are read end to end: a container that
    /// begins in one field and ends in the next is found.
    #[test]
    fn the_fields_of_a_frame_are_one_run() {
        let whole = wrapped(&[7, 7], 0);
        let (head, tail) = whole.split_at(5);
        let fields = vec![vec![0x00], head.to_vec(), tail.to_vec()];
        let data = joined(&fields);
        assert_eq!(data.len(), whole.len() + 1);
        assert_eq!(opened(&data), [(1, true)]);
        assert_eq!(opened(head), [(0, false)]);
    }

    #[test]
    fn oversized_payload_is_rejected_not_panicked() {
        let mut w = BitWriter::default();
        w.push(2, 0);
        w.push(3, 0);
        w.push(5, 11);
        w.push(4, 0); // no sample offset, duration, group id or codec data
        w.push(1, 1); // discard_unknown_payload: nothing else follows in the config
        w.push(8, 200); // size 200 but no bytes follow
        w.push(1, 0);
        assert_eq!(
            parse_evolution(&w.bytes),
            Err(ContainerError::Malformed(
                "payload size exceeds the container"
            ))
        );
        assert!(parse_evolution(&[]).is_err());
    }

    /// `emdf_payload_config()` written field by field and read back. The
    /// constants are what DEE writes, measured on the fixture and on every
    /// JOC stream of the corpus: no sample offset, no duration, group id 0, no
    /// codec data, not discarded, and for JOC frame aligned, not duplicated,
    /// priority and `proc_allowed` 0; OAMD is not frame aligned, so the last
    /// four fields are absent from it.
    #[derive(Debug, Clone, Copy)]
    struct ConfigBits {
        duration: Option<u64>,
        group_id: Option<u64>,
        codec_data: Option<u64>,
        discard: bool,
        frame_aligned: bool,
        create: bool,
        remove: bool,
        priority: u64,
        proc_allowed: u64,
    }

    impl ConfigBits {
        const JOC: Self = Self {
            duration: None,
            group_id: Some(0),
            codec_data: None,
            discard: false,
            frame_aligned: true,
            create: false,
            remove: false,
            priority: 0,
            proc_allowed: 0,
        };
        const OAMD: Self = Self {
            frame_aligned: false,
            ..Self::JOC
        };

        fn parse(self) -> PayloadConfig {
            let mut w = BitWriter::default();
            w.push(1, 0); // smploffste
            match self.duration {
                Some(d) => {
                    w.push(1, 1);
                    w.push(11, d);
                    w.push(1, 0);
                }
                None => w.push(1, 0),
            }
            match self.group_id {
                Some(g) => {
                    w.push(1, 1);
                    w.push(2, g);
                    w.push(1, 0);
                }
                None => w.push(1, 0),
            }
            match self.codec_data {
                Some(c) => {
                    w.push(1, 1);
                    w.push(8, c);
                }
                None => w.push(1, 0),
            }
            w.push(1, u64::from(self.discard));
            if !self.discard {
                w.push(1, u64::from(self.frame_aligned));
                if self.frame_aligned {
                    w.push(1, u64::from(self.create));
                    w.push(1, u64::from(self.remove));
                    w.push(5, self.priority);
                    w.push(2, self.proc_allowed);
                }
            }
            w.push(8, 0);
            read_config(&mut BitReader::new(&w.bytes), Flavor::Emdf).unwrap()
        }
    }

    /// Table 56 of TS 103 420 on the configurations DEE writes: nothing to
    /// report, and a payload the table does not cover is not held to it.
    #[test]
    fn the_configurations_dee_writes_meet_table_56() {
        assert_eq!(
            table_56_violations(PAYLOAD_ID_JOC, &ConfigBits::JOC.parse()),
            Vec::<&str>::new()
        );
        let oamd = ConfigBits::OAMD.parse();
        assert_eq!((oamd.create_duplicate, oamd.priority), (None, None));
        assert_eq!(
            table_56_violations(PAYLOAD_ID_OAMD, &oamd),
            Vec::<&str>::new()
        );
        // payload 1 as the same encoder configures it
        let other = ConfigBits {
            duration: Some(1536),
            group_id: None,
            ..ConfigBits::OAMD
        };
        assert!(table_56_violations(1, &other.parse()).is_empty());
    }

    /// Every field the table fixes, one at a time, on both payloads.
    #[test]
    fn a_field_outside_table_56_is_named() {
        let j = ConfigBits::JOC;
        for (bits, violation) in [
            (
                ConfigBits {
                    duration: Some(1536),
                    ..j
                },
                "duratione is 1, Table 56 requires 0",
            ),
            (
                ConfigBits {
                    group_id: None,
                    ..j
                },
                "groupide is 0, Table 56 requires 1",
            ),
            (
                ConfigBits { discard: true, ..j },
                "discard_unknown_payload is 1, Table 56 requires 0",
            ),
            (
                ConfigBits { create: true, ..j },
                "create_duplicate is 1, Table 56 requires 0",
            ),
            (
                ConfigBits { remove: true, ..j },
                "remove_duplicate is 1, Table 56 requires 0",
            ),
            (
                ConfigBits { priority: 3, ..j },
                "priority is not 0, Table 56 requires 0",
            ),
            (
                ConfigBits {
                    proc_allowed: 2,
                    ..j
                },
                "proc_allowed is not 0, Table 56 requires 0",
            ),
        ] {
            let cfg = bits.parse();
            for id in [PAYLOAD_ID_OAMD, PAYLOAD_ID_JOC] {
                assert_eq!(
                    table_56_violations(id, &cfg),
                    vec![violation],
                    "payload {id}"
                );
            }
        }
        // Table 56 prints codecdatae 1, and clause H.2.2.3.7 of TS 102 366,
        // which the table cites, requires 0. Every payload measured carries 0,
        // so the field is held to the clause: no codec data is right, and a
        // payload that carries the byte is reported whatever the byte says.
        let bits = ConfigBits {
            codec_data: None,
            ..j
        };
        assert!(table_56_violations(PAYLOAD_ID_JOC, &bits.parse()).is_empty());
        for codec_data in [Some(0), Some(0x5A)] {
            let bits = ConfigBits { codec_data, ..j };
            assert_eq!(
                table_56_violations(PAYLOAD_ID_JOC, &bits.parse()),
                vec!["codecdatae is 1, clause H.2.2.3.7 of TS 102 366 requires 0"],
                "codec_data {codec_data:?}"
            );
        }
    }

    /// Table 56's `groupid` row relates the two payloads of one container.
    #[test]
    fn the_oamd_and_joc_payloads_share_a_group_id() {
        let payload = |id, group_id| Payload {
            id,
            config: PayloadConfig {
                group_id,
                ..PayloadConfig::default()
            },
            data: Vec::new(),
            data_bit: 0,
        };
        let container = |payloads| Container {
            version: 0,
            key_id: 0,
            payloads,
            protection: Protection::default(),
            len_bits: 0,
            fill_nonzero: false,
        };
        let same = container(vec![
            payload(PAYLOAD_ID_OAMD, Some(0)),
            payload(PAYLOAD_ID_JOC, Some(0)),
        ]);
        assert_eq!(table_56_group_violation(&same), None);
        let apart = container(vec![
            payload(PAYLOAD_ID_OAMD, Some(0)),
            payload(PAYLOAD_ID_JOC, Some(1)),
        ]);
        assert_eq!(
            table_56_group_violation(&apart),
            Some("groupid of the OAMD and JOC payloads differ, Table 56 requires them equal")
        );
        let alone = container(vec![payload(PAYLOAD_ID_JOC, Some(1))]);
        assert_eq!(table_56_group_violation(&alone), None);
    }
}

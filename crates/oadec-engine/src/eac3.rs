//! E-AC-3 / AC-3 commands: `info`, `verify`, `decode` and `compare` for
//! streams that start with the `0x0B77` sync word.

use std::cell::Cell;
use std::collections::{BTreeMap, VecDeque};
use std::fs::File;
use std::io::{self, BufReader, Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::time::Instant;

use anyhow::{Context, Result, bail};
use oadec_diag::{Location, Provenance, Severity};
use oadec_eac3::{
    ChannelLoc, Coverage, Decoder, Eac3Error, FrameHeader, FrameInput, OnCrcError, Options,
    ProgramConfig, ProgramDecoder, ProgramFrame, RuleId, SubstreamKey, Syntax, find_sync,
    frame::crc_ok,
};
use oadec_emdf::container::{self, ContainerError, PAYLOAD_ID_JOC, PAYLOAD_ID_OAMD};
use oadec_emdf::joc::{Joc, JocError, JocHeader, Slope, SparseReading};
use oadec_emdf::oamd::Oamd;
use serde_json::{Value, json};

use crate::decode::{Format, Order, format_duration};
use crate::eac3_objects::joc_place_at_a_glance;
use crate::erasure::{Lost, Units, Verdict, View};
use crate::fill::{self, Fill, Filler};
use crate::integrity::{Findings, Missing, MissingBasis};
use crate::joc_part::{JocChange, JocGroup, JocPart, JocSeen, stands_after};
use crate::missing::{JocCounter, JocSeq, MissingList};
use crate::source::Source;

/// The findings of a pass over an AC-3 family stream, by rule.
type Diag = oadec_diag::Tally<RuleId>;

/// The place of a finding in frame group `index`.
fn frame_at(index: u64) -> Location {
    Location {
        unit: Some(index),
        ..Location::default()
    }
}

/// What a delivery says of the frames that lost their JOC payload, and of
/// the containers that do not open beside one that does.
pub(crate) const JOC_MISSING: &str = "frames without the JOC payload the programme carries";
pub(crate) const BROKEN_CONTAINERS: &str = "EMDF containers beside another that did not open";

/// Whether the file is an AC-3 family stream: one that starts with a sync
/// word, or one cut inside a frame, whose frames follow each other further on.
pub fn is_eac3(source: &Source) -> Result<bool> {
    let mut f = source
        .open()
        .with_context(|| format!("opening {}", source.name()))?;
    let mut head = vec![0u8; SNIFF_BYTES];
    let n = f.read(&mut head)?;
    head.truncate(n);
    Ok(is_eac3_head(&head))
}

/// [`is_eac3`] of the first bytes of a stream, as one read of
/// [`SNIFF_BYTES`] gives them: all of them where the stream is shorter.
pub(crate) fn is_eac3_head(head: &[u8]) -> bool {
    // The first two bytes are not enough. A Blu-ray TrueHD track can carry an
    // AC-3 core frame in front of the MLP stream, so a file that opens with
    // the AC-3 sync word may still be TrueHD; FFmpeg and MediaInfo both give
    // up on one. A major sync with an access-unit chain behind it decides.
    if truehd_start(head).is_some() {
        return false;
    }
    head.starts_with(&[0x0B, 0x77]) || frames_start(head).is_some()
}

/// The offset where a chain of syncframes starts inside `head`, if one does.
///
/// A sync word of two bytes stands in any 64 KiB by chance, so a frame counts
/// here only with the ones behind it: each header reads, and the next sync
/// word stands where the frame ends. What a file format wraps is not looked
/// for: its frames are not one run of bytes, and its tables would be read as
/// damage.
fn frames_start(head: &[u8]) -> Option<usize> {
    const CHAIN: usize = 4;
    let wrapped = head.starts_with(&[0x1A, 0x45, 0xDF, 0xA3])
        || [
            b"ftyp", b"styp", b"sidx", b"moof", b"moov", b"free", b"mdat",
        ]
        .iter()
        .any(|kind| head.get(4..8) == Some(&kind[..]));
    if wrapped {
        return None;
    }
    let mut at = 0;
    while let Some(found) = find_sync(head, at) {
        let (mut end, mut linked) = (found, 0);
        while linked < CHAIN
            && let Some(frame) = head.get(end..)
            && let Ok(header) = FrameHeader::parse(frame)
        {
            end += header.frame_bytes;
            linked += 1;
        }
        // the last frames of a short file are chain enough where they end it
        if linked == CHAIN || linked > 1 && end == head.len() {
            return Some(found);
        }
        at = found + 1;
    }
    None
}

/// How far into a file to look for the shape of the stream.
pub(crate) const SNIFF_BYTES: usize = 64 << 10;

/// The offset where a TrueHD stream starts inside `head`, if one does.
///
/// A four-byte sync word turns up in audio data about once every four
/// gigabytes, so finding one proves nothing on its own; the access-unit
/// lengths in front of it have to chain as well.
fn truehd_start(head: &[u8]) -> Option<usize> {
    const CHAIN: usize = 8;
    let mut at = 0usize;
    while at + 8 <= head.len() {
        let word = u32::from_be_bytes(head[at + 4..at + 8].try_into().ok()?);
        if word == oadec_truehd::sync::SYNC_FBA || word == oadec_truehd::sync::SYNC_FBB {
            let mut off = at;
            let mut linked = 0;
            while linked < CHAIN && off + 2 <= head.len() {
                let len = usize::from(u16::from_be_bytes([head[off], head[off + 1]]) & 0x0FFF) * 2;
                if len < 8 || off + len > head.len() {
                    break;
                }
                off += len;
                linked += 1;
            }
            if linked >= CHAIN || off >= head.len() {
                return Some(at);
            }
        }
        at += 1;
    }
    None
}

/// Streams the syncframes of a file: `on_frame(offset, bytes, header)`.
/// Returns `(frames, sync_errors, skipped_bytes)`.
pub fn for_each_frame(
    source: &Source,
    on_frame: impl FnMut(u64, &[u8], &FrameHeader) -> Result<()>,
) -> Result<(u64, u64, u64)> {
    for_each_frame_and_gap(source, on_frame, |_, _, _| {})
}

/// [`for_each_frame`], which also says where the stream was no syncframe:
/// `on_gap(offset, sync_error, bytes)` is called for every sync error that is
/// counted and for every run of bytes that is skipped, with the offset in the
/// file it is at, so that the calls add up to the two totals returned. A
/// call with no bytes that is no sync error may close the pass: the end of
/// the stream, found by a read that gave nothing.
fn for_each_frame_and_gap(
    source: &Source,
    on_frame: impl FnMut(u64, &[u8], &FrameHeader) -> Result<()>,
    on_gap: impl FnMut(u64, bool, u64),
) -> Result<(u64, u64, u64)> {
    frames_and_gaps(source, READ_BYTES, on_frame, on_gap)
}

/// What a pass that delivers a stream is handed of it.
pub(crate) enum Cut<'a> {
    /// A syncframe; one whose own header does not read is
    /// [`FrameInput::is_lost`], and is counted with the gaps.
    Frame(FrameInput<'a>),
    /// Bytes that are no syncframe, as [`for_each_frame_and_gap`] tells them.
    Gap {
        offset: u64,
        sync_error: bool,
        bytes: u64,
    },
}

/// The syncframes of a file and what is between them, for a pass that
/// delivers the stream under `policy`. Where that is to conceal, a frame
/// whose header does not read is handed over where it can be told
/// ([`crate::erasure`]), and the stream is cut as [`Splitter`] cuts one that
/// arrives; else it is cut as [`for_each_frame`] cuts it. Returns what that
/// returns.
pub(crate) fn for_each_cut(
    source: &Source,
    policy: OnCrcError,
    on: impl FnMut(Cut<'_>) -> Result<()>,
) -> Result<(u64, u64, u64)> {
    for_each_cut_read(source, policy, || Ok(()), on)
}

/// [`for_each_cut`], which calls `before_read` before every read of the
/// source. An error of it ends the pass, and that read is not made.
pub(crate) fn for_each_cut_read(
    source: &Source,
    policy: OnCrcError,
    before_read: impl FnMut() -> Result<()>,
    on: impl FnMut(Cut<'_>) -> Result<()>,
) -> Result<(u64, u64, u64)> {
    if policy == OnCrcError::Conceal {
        return cut_concealing(source, READ_BYTES, before_read, on);
    }
    // told from two places that are two closures
    let on = std::cell::RefCell::new((on, Ok(())));
    let totals = frames_between_reads(
        source,
        READ_BYTES,
        before_read,
        |offset, bytes, header| {
            let (on, gap) = &mut *on.borrow_mut();
            std::mem::replace(gap, Ok(()))?;
            on(Cut::Frame(FrameInput::new(bytes, header).at(offset)))
        },
        |offset, sync_error, bytes| {
            let (on, gap) = &mut *on.borrow_mut();
            if gap.is_ok() {
                *gap = on(Cut::Gap {
                    offset,
                    sync_error,
                    bytes,
                });
            }
        },
    )?;
    on.into_inner().1?;
    Ok(totals)
}

/// [`for_each_cut_read`] under [`OnCrcError::Conceal`], reading `read_bytes`
/// at a time.
fn cut_concealing(
    source: &Source,
    read_bytes: usize,
    mut before_read: impl FnMut() -> Result<()>,
    mut on: impl FnMut(Cut<'_>) -> Result<()>,
) -> Result<(u64, u64, u64)> {
    let mut progress = source.walk("reading", source.size().unwrap_or(0));
    let mut file = source.open()?;
    let mut piece = vec![0u8; read_bytes];
    let mut splitter = Splitter::new(read_bytes).concealing(true);
    let mut frames = 0;
    loop {
        match splitter.next() {
            Split::Frame {
                offset,
                bytes,
                header,
                crc,
                ..
            } => {
                progress.at(offset);
                frames += 1;
                on(Cut::Frame(
                    FrameInput::new(bytes, &header).at(offset).with_crc(crc),
                ))?;
            }
            Split::Lost(lost) => {
                progress.at(lost.offset);
                on(Cut::Frame(lost.input()))?;
            }
            Split::Gap {
                offset,
                sync_error,
                bytes,
            } => on(Cut::Gap {
                offset,
                sync_error,
                bytes,
            })?,
            Split::Wait => {
                before_read()?;
                match file.read(&mut piece)? {
                    0 => splitter.finish(),
                    read => splitter.push(&piece[..read]),
                }
            }
            Split::End => break,
        }
    }
    progress.finish(splitter.lo);
    Ok((frames, splitter.sync_errors, splitter.skipped))
}

/// What one read asks the source for.
pub(crate) const READ_BYTES: usize = 4 << 20;

/// [`for_each_frame_and_gap`] with the size of a read as `read_bytes`, which
/// a test makes small enough for a short stream to be read in many pieces.
fn frames_and_gaps(
    source: &Source,
    read_bytes: usize,
    on_frame: impl FnMut(u64, &[u8], &FrameHeader) -> Result<()>,
    on_gap: impl FnMut(u64, bool, u64),
) -> Result<(u64, u64, u64)> {
    frames_between_reads(source, read_bytes, || Ok(()), on_frame, on_gap)
}

/// [`frames_and_gaps`] with what [`for_each_cut_read`] calls.
fn frames_between_reads(
    source: &Source,
    read_bytes: usize,
    mut before_read: impl FnMut() -> Result<()>,
    mut on_frame: impl FnMut(u64, &[u8], &FrameHeader) -> Result<()>,
    mut on_gap: impl FnMut(u64, bool, u64),
) -> Result<(u64, u64, u64)> {
    let file_bytes = source.size().unwrap_or(0);
    let mut progress = source.walk("reading", file_bytes);
    let mut file = BufReader::with_capacity(read_bytes, source.open()?);
    // What has been read and not yet taken is `buf[at..]`. A frame that is
    // taken moves `at` and nothing else. The bytes behind it are given up
    // when the buffer is filled again, once in four megabytes: giving them
    // up at every frame moved what was left of those four megabytes down
    // the buffer a frame at a time, some four gigabytes for a minute of
    // audio.
    let mut buf: Vec<u8> = Vec::with_capacity(2 * read_bytes);
    let mut at = 0usize;
    let mut base: u64 = 0; // file offset of buf[at]
    let mut frames = 0u64;
    let mut sync_errors = 0u64;
    let mut skipped = 0u64;
    let mut eof = false;
    loop {
        if buf.len() - at < 4096 && !eof {
            before_read()?;
            eof = !fill(&mut buf, &mut at, &mut file, read_bytes)?;
        }
        let window = &buf[at..];
        if window.len() < 8 {
            if eof {
                on_gap(base, false, window.len() as u64);
                skipped += window.len() as u64;
                base += window.len() as u64;
                break;
            }
            continue;
        }
        progress.at(base);
        let Some(pos) = find_sync(window, 0) else {
            let none = without_sync(window, eof);
            on_gap(base, false, none as u64);
            skipped += none as u64;
            base += none as u64;
            at += none;
            if eof {
                break;
            }
            continue;
        };
        if pos > 0 {
            on_gap(base, true, pos as u64);
            sync_errors += 1;
            skipped += pos as u64;
            at += pos;
            base += pos as u64;
            continue;
        }
        let header = match FrameHeader::parse(window) {
            Ok(h) => h,
            Err(_) => {
                on_gap(base, true, 1);
                sync_errors += 1;
                skipped += 1;
                at += 1;
                base += 1;
                continue;
            }
        };
        if window.len() < header.frame_bytes {
            if eof {
                on_gap(base, false, window.len() as u64);
                skipped += window.len() as u64;
                base += window.len() as u64;
                break;
            }
            let most = (header.frame_bytes - window.len()).max(read_bytes);
            before_read()?;
            eof = !fill(&mut buf, &mut at, &mut file, most)?;
            continue;
        }
        // the next frame must start with a sync word (or the file must end)
        let next_ok = window.len() == header.frame_bytes && eof
            || window.len() < header.frame_bytes + 2
            || window[header.frame_bytes..header.frame_bytes + 2] == [0x0B, 0x77];
        if !next_ok {
            on_gap(base, true, 1);
            sync_errors += 1;
            skipped += 1;
            at += 1;
            base += 1;
            continue;
        }
        on_frame(base, &window[..header.frame_bytes], &header)?;
        frames += 1;
        base += header.frame_bytes as u64;
        at += header.frame_bytes;
        if at == buf.len() && eof {
            break;
        }
    }
    // The line is cleared when `progress` is dropped, which also covers the
    // `?` on on_frame above.
    progress.finish(base);
    Ok((frames, sync_errors, skipped))
}

/// How many bytes of `window`, which has no sync word in it, belong to none:
/// the last may be the first byte of one, unless the stream ends there.
fn without_sync(window: &[u8], ends: bool) -> usize {
    window.len() - usize::from(!ends && window.ends_with(&[0x0B]))
}

/// Gives up the bytes of `buf` before `at`, which have been taken, and reads
/// up to `most` more onto its end with one read; `false` when the source
/// gave none, which is its end. After an error of the source the buffer is
/// not what it was, and the pass is over.
fn fill(
    buf: &mut Vec<u8>,
    at: &mut usize,
    from: &mut impl Read,
    most: usize,
) -> std::io::Result<bool> {
    buf.drain(..*at);
    *at = 0;
    let held = buf.len();
    buf.resize(held + most, 0);
    let read = from.read(&mut buf[held..])?;
    buf.truncate(held + read);
    Ok(read > 0)
}

/// What [`Splitter::next`] came to.
#[derive(Debug)]
pub(crate) enum Split<'a> {
    /// A syncframe, at `offset` in the stream.
    Frame {
        offset: u64,
        bytes: &'a [u8],
        header: FrameHeader,
        /// Whether its checksum holds, where that was read.
        crc: Option<bool>,
        /// A sync word follows it, or the end of the stream. One that conceals
        /// takes a sound frame without.
        followed: bool,
    },
    /// A syncframe whose own header does not read, from a splitter that is
    /// [`Splitter::concealing`]. It is counted as a sync error and as bytes
    /// skipped, and no gap is told of it.
    Lost(LostFrame<'a>),
    /// Bytes that are no syncframe: what `on_gap` of [`frames_and_gaps`] is
    /// told.
    Gap {
        offset: u64,
        sync_error: bool,
        bytes: u64,
    },
    /// Nothing can be decided before more bytes come, or the end.
    Wait,
    /// The stream has ended, and everything in it was told.
    End,
}

/// A syncframe whose own header does not read ([`crate::erasure`]).
#[derive(Debug)]
#[doc(hidden)]
pub struct LostFrame<'a> {
    /// Where it begins in the stream.
    pub offset: u64,
    /// Its bytes, as they came.
    pub bytes: &'a [u8],
    /// The header of its place in the access unit, with its size.
    pub header: FrameHeader,
    /// The channel map of that place.
    pub(crate) chanmap: Option<u16>,
}

impl LostFrame<'_> {
    /// The frame as a decoder takes it.
    pub(crate) fn input(&self) -> FrameInput<'_> {
        FrameInput::lost(self.bytes, &self.header, self.chanmap).at(self.offset)
    }
}

/// What a [`Splitter`] that conceals knows beside the bytes.
#[derive(Debug, Default)]
struct Concealing {
    units: Units,
    /// Where the last frame ended, if nothing was left out since.
    edge: Option<u64>,
    /// The place in the stream that was last judged, and what of the frame
    /// there [`Verdict::AsRead`] says.
    judged: Option<u64>,
    crc: Option<bool>,
    keep: bool,
    followed: bool,
    /// Where the stream has to reach before the next place can be judged.
    needs: u64,
    /// Where the last frame that was one for certain ended, and the bytes
    /// whose checksum was computed since.
    taken: u64,
    spent: u64,
    /// All of those.
    #[cfg(test)]
    spent_in_all: u64,
    /// Frames whose headers do not read, not yet told.
    lost: std::collections::VecDeque<Lost>,
}

impl Concealing {
    /// The bytes whose checksum may be computed in a look from `at`: no more
    /// than 4 MiB and a quarter of those gone through since the last frame.
    fn credit(&self, at: u64) -> usize {
        let credit = ((4 << 20) + (at - self.taken) / 4).saturating_sub(self.spent);
        usize::try_from(credit).unwrap_or(usize::MAX)
    }

    /// A frame ends at `edge`, one for certain if `sure`.
    fn frame(&mut self, edge: u64, sure: bool) {
        self.edge = Some(edge);
        if sure {
            self.taken = edge;
            self.spent = 0;
        }
    }
}

/// What [`Splitter::consult`] came to.
enum Consulted {
    /// The bytes are what the framer reads them as.
    AsRead,
    Wait,
    Lost(Lost),
    Skip(u64),
}

/// [`frames_and_gaps`] for bytes that are pushed as they arrive.
///
/// What it tells is what [`frames_and_gaps`] tells of the same bytes in a
/// file read `read_bytes` at a time, wherever the pieces were cut: the same
/// syncframes, the same gaps, the same sync errors. The reads of the file are
/// where it decides how a run of bytes that is no syncframe is told, so they
/// are counted here as they would fall; nothing waits for them that does not
/// depend on them, and a syncframe is told as soon as it and the two bytes
/// after it are in.
#[derive(Debug)]
pub(crate) struct Splitter {
    read_bytes: usize,
    /// The bytes pushed and not yet given up, from offset `start`.
    data: Vec<u8>,
    start: u64,
    /// Where the window of the file's reader begins: the next byte to decide.
    lo: u64,
    /// Where its window ends once the stream is long enough: what its reads
    /// asked for so far.
    target: u64,
    /// The file's reader was given nothing by its last read.
    eof: bool,
    /// The stream has ended.
    finished: bool,
    ended: bool,
    /// The step the reader is at has been filled for: a step that waited
    /// for bytes goes on where it waited, and is not filled for again.
    filled: bool,
    /// Frames whose headers do not read are told where they can be, and a
    /// sound one is taken whatever follows it.
    concealing: Option<Box<Concealing>>,
    /// Sync errors and bytes skipped so far.
    pub(crate) sync_errors: u64,
    pub(crate) skipped: u64,
}

impl Splitter {
    pub(crate) fn new(read_bytes: usize) -> Self {
        Self {
            read_bytes,
            data: Vec::new(),
            start: 0,
            lo: 0,
            target: 0,
            eof: false,
            finished: false,
            ended: false,
            filled: false,
            concealing: None,
            sync_errors: 0,
            skipped: 0,
        }
    }

    /// For a pass that delivers the stream and conceals what is damaged of
    /// it, if `on`: [`Split::Lost`] is told where it can be.
    pub(crate) fn concealing(mut self, on: bool) -> Self {
        self.concealing = on.then(Box::default);
        self
    }

    /// The next bytes of the stream.
    pub(crate) fn push(&mut self, bytes: &[u8]) {
        let taken = (self.lo - self.start) as usize;
        if taken > 0 && taken >= self.data.len() / 2 {
            self.data.drain(..taken);
            self.start = self.lo;
        }
        self.data.extend_from_slice(bytes);
    }

    /// The stream has ended.
    pub(crate) fn finish(&mut self) {
        self.finished = true;
    }

    fn data_end(&self) -> u64 {
        self.start + self.data.len() as u64
    }

    /// The end of the window as far as the bytes in hand show it: the end
    /// itself, or less.
    fn known_end(&self) -> u64 {
        self.target.min(self.data_end())
    }

    /// The end of the window, where it is known.
    fn end(&self) -> Option<u64> {
        (self.finished || self.data_end() >= self.target).then(|| self.known_end())
    }

    /// One read of `most` bytes by the file's reader, which gives what is
    /// left of the stream up to that; `None` where that is not known yet.
    fn fill(&mut self, most: usize) -> Option<()> {
        let end = self.end()?;
        if self.data_end() > end {
            self.target = end + most as u64;
        } else if self.finished {
            self.eof = true;
        } else {
            return None;
        }
        Some(())
    }

    fn bytes(&self, from: u64, to: u64) -> &[u8] {
        &self.data[(from - self.start) as usize..(to - self.start) as usize]
    }

    fn gap(&mut self, sync_error: bool, bytes: u64) -> Split<'_> {
        self.filled = false;
        let offset = self.lo;
        self.sync_errors += u64::from(sync_error);
        self.skipped += bytes;
        self.pass(bytes);
        if let Some(c) = &mut self.concealing
            && bytes > 0
        {
            c.units.gap();
            c.edge = None;
        }
        Split::Gap {
            offset,
            sync_error,
            bytes,
        }
    }

    /// Whether the bytes it holds, from the place it is at, have no sync word
    /// in them: without one behind them nothing begins there.
    pub(crate) fn is_lost(&self) -> bool {
        find_sync(self.bytes(self.lo, self.data_end()), 0).is_none()
    }

    /// The bytes it holds.
    #[cfg(test)]
    pub(crate) fn held(&self) -> usize {
        self.data.len()
    }

    /// The bytes whose checksum was computed to conceal.
    #[cfg(test)]
    pub(crate) fn spent(&self) -> u64 {
        self.concealing.as_ref().map_or(0, |c| c.spent_in_all)
    }

    /// Goes on `bytes` further, which may be past what was asked for.
    fn pass(&mut self, bytes: u64) {
        self.filled = false;
        self.lo += bytes;
        self.target = self.target.max(self.lo);
    }

    /// What is known of the bytes at the place the splitter is at, beside
    /// what the framer reads there.
    fn consult(&mut self) -> Consulted {
        let (lo, end) = (self.lo, self.data_end());
        let Some(c) = &mut self.concealing else {
            return Consulted::AsRead;
        };
        if let Some(lost) = c.lost.pop_front() {
            return Consulted::Lost(lost);
        }
        if self.ended || c.judged == Some(lo) {
            return Consulted::AsRead;
        }
        if !self.finished && end < c.needs {
            return Consulted::Wait;
        }
        let credit = c.credit(lo);
        let left = std::cell::Cell::new(credit);
        let view = View {
            data: &self.data[(lo - self.start) as usize..],
            over: self.finished,
            left: &left,
        };
        let verdict = c.units.judge(view, c.edge == Some(lo));
        if !matches!(verdict, Verdict::Wait(_)) {
            let spent = (credit - left.get()) as u64;
            c.spent += spent;
            #[cfg(test)]
            {
                c.spent_in_all += spent;
            }
        }
        match verdict {
            Verdict::Wait(bytes) => {
                c.needs = lo + bytes as u64;
                Consulted::Wait
            }
            Verdict::AsRead {
                crc,
                keep,
                followed,
            } => {
                c.judged = Some(lo);
                c.crc = crc;
                c.keep = keep;
                c.followed = followed;
                Consulted::AsRead
            }
            Verdict::Lost(lost) => {
                c.lost = lost.into();
                c.lost
                    .pop_front()
                    .map_or(Consulted::AsRead, Consulted::Lost)
            }
            Verdict::Skip(bytes) => Consulted::Skip(bytes as u64),
        }
    }

    /// A frame at the place the splitter is at whose header does not read.
    fn lost(&mut self, lost: Lost) -> Split<'_> {
        let (offset, bytes) = (self.lo, lost.header.frame_bytes as u64);
        self.sync_errors += 1;
        self.skipped += bytes;
        self.pass(bytes);
        if let Some(c) = &mut self.concealing {
            c.units.lost(&lost);
            c.frame(self.lo, lost.proved);
        }
        self.ended = self.eof && self.end() == Some(self.lo);
        Split::Lost(LostFrame {
            offset,
            bytes: self.bytes(offset, offset + bytes),
            header: lost.header,
            chanmap: lost.chanmap,
        })
    }

    /// What the next bytes are.
    pub(crate) fn next(&mut self) -> Split<'_> {
        match self.consult() {
            Consulted::AsRead => {}
            Consulted::Wait => return Split::Wait,
            Consulted::Lost(lost) => return self.lost(lost),
            Consulted::Skip(bytes) => return self.gap(true, bytes),
        }
        loop {
            if self.ended {
                return Split::End;
            }
            let lo = self.lo;
            // the reader is filled again when less than 4096 bytes are left,
            // once a step
            if !self.filled {
                if !self.eof && self.known_end() - lo < 4096 {
                    match self.end() {
                        None => return Split::Wait,
                        Some(end) if end - lo < 4096 => {
                            if self.fill(self.read_bytes).is_none() {
                                return Split::Wait;
                            }
                        }
                        Some(_) => {}
                    }
                }
                self.filled = true;
            }
            let known = self.known_end();
            if known - lo < 8 {
                let Some(end) = self.end() else {
                    return Split::Wait;
                };
                if end - lo < 8 {
                    if self.eof {
                        self.ended = true;
                        return self.gap(false, end - lo);
                    }
                    self.filled = false;
                    continue;
                }
            }
            let Some(pos) = find_sync(self.bytes(lo, known), 0) else {
                // none in the window: it is skipped, once its end is known
                let Some(end) = self.end() else {
                    return Split::Wait;
                };
                self.ended = self.eof;
                let none = without_sync(self.bytes(lo, end), self.eof);
                return self.gap(false, none as u64);
            };
            if pos > 0 {
                return self.gap(true, pos as u64);
            }
            let Ok(header) = FrameHeader::parse(self.bytes(lo, known)) else {
                return self.gap(true, 1);
            };
            let fb = header.frame_bytes as u64;
            if known - lo < fb {
                let Some(end) = self.end() else {
                    return Split::Wait;
                };
                if end - lo < fb {
                    if self.eof {
                        self.ended = true;
                        return self.gap(false, end - lo);
                    }
                    let most = ((fb - (end - lo)) as usize).max(self.read_bytes);
                    if self.fill(most).is_none() {
                        return Split::Wait;
                    }
                    self.filled = false;
                    continue;
                }
            }
            // the next frame must start with a sync word, or the window end
            let next_ok = if known - lo >= fb + 2 {
                self.bytes(lo + fb, lo + fb + 2) == [0x0B, 0x77]
            } else {
                let Some(end) = self.end() else {
                    return Split::Wait;
                };
                (end - lo == fb && self.eof) || end - lo < fb + 2
            };
            if !next_ok && !self.concealing.as_ref().is_some_and(|c| c.keep) {
                return self.gap(true, 1);
            }
            self.pass(fb);
            self.ended = self.eof && self.end() == Some(self.lo);
            let bytes = &self.data[(lo - self.start) as usize..][..fb as usize];
            let (mut crc, mut followed) = (None, next_ok);
            if let Some(c) = &mut self.concealing {
                followed = c.followed;
                let holds = c.crc.unwrap_or_else(|| crc_ok(bytes, &header));
                if holds {
                    c.units.sound(bytes, &header);
                } else {
                    c.units.failing(&header);
                }
                c.frame(self.lo, holds);
                crc = Some(holds);
            }
            return Split::Frame {
                offset: lo,
                bytes,
                header,
                crc,
                followed,
            };
        }
    }
}

fn syntax_name(h: &FrameHeader) -> &'static str {
    match h.syntax {
        Syntax::Ac3 => "AC-3",
        Syntax::Eac3 => "E-AC-3",
    }
}

/// The channels a decode writes and the samples of each, in programme order.
///
/// The whole programme by default. With `core_only` the independent
/// substream's own channels, which is the 5.1-compatible downmix a decoder
/// limited to 5.1 would produce and clause E.2.8.2 allows -- useful for
/// comparing against a reference decoder that only renders that far.
pub(crate) fn output_channels(
    frame: &ProgramFrame,
    core_only: bool,
) -> (Vec<ChannelLoc>, Vec<&[f32]>) {
    if core_only {
        let part = &frame.parts[0];
        return (
            part.locations.clone(),
            part.decoded.pcm.iter().map(Vec::as_slice).collect(),
        );
    }
    (
        frame.layout.channels.clone(),
        (0..frame.channels()).map(|i| frame.channel(i)).collect(),
    )
}

/// The channels of a frame fitted to `opened`, the channels the output
/// began with: each channel of `opened` is the frame's channel at its
/// location, or `silence` where the frame has none, and a channel of the
/// frame `opened` does not have is left out.
///
/// It is the rule [`oadec_eac3::LayoutPolicy::Fixed`] keeps the programme
/// to, for the core alone (`--core-only`), whose channels the programme
/// decoder hands over as the core codes them. A frame with the channels the
/// output began with, which is every frame of most streams, comes back as it
/// was given; the check is one comparison of locations a frame, outside the
/// loop over its samples. `silence` holds at least the samples of a frame.
///
/// Round 7 fix: the order of the output was taken from the first frame and
/// applied to whatever the core of a later frame carried, so a core of
/// fewer channels panicked and one of others was written under the wrong
/// names.
pub(crate) fn fit_channels<'a>(
    opened: &[ChannelLoc],
    chans: &[ChannelLoc],
    pcm: Vec<&'a [f32]>,
    silence: &'a [f32],
) -> Vec<&'a [f32]> {
    if chans == opened {
        return pcm;
    }
    opened
        .iter()
        .map(|loc| {
            chans
                .iter()
                .position(|c| c == loc)
                .map_or(silence, |i| pcm[i])
        })
        .collect()
}

/// Output channel indices (into the coded order) for the requested order.
///
/// Interchange order is the order of the WAVE mask bits, which each channel
/// location carries with it, so the order and the mask below can never
/// disagree.
pub(crate) fn output_order(chans: &[ChannelLoc], order: Order) -> Vec<usize> {
    let mut idx: Vec<usize> = (0..chans.len()).collect();
    if order == Order::Interchange {
        idx.sort_by_key(|&i| chans[i].interchange_rank());
    }
    idx
}

/// The samples of a frame as the bytes of a delivery: a sample of every
/// channel in turn, in `order`, each a 32-bit float with its low byte first.
///
/// `bytes` is made the size of the frame and every byte of it is written, so
/// it can be the buffer of the frame before and is allocated once.
pub(crate) fn interleave(bytes: &mut Vec<u8>, pcm: &[&[f32]], order: &[usize], samples: usize) {
    let channels = order.len();
    bytes.resize(samples * channels * 4, 0);
    // A channel at a time: one run through the samples of a channel and one
    // through the buffer, with nothing to grow and no length to keep. Pushed
    // onto a vector a sample of every channel at a time, the same samples
    // took a tenth longer to deliver in one build than in the next, with not
    // a line of the loop changed.
    for (at, &ch) in order.iter().enumerate() {
        let slots = bytes.chunks_exact_mut(channels * 4);
        for (slot, sample) in slots.zip(&pcm[ch][..samples]) {
            slot[at * 4..at * 4 + 4].copy_from_slice(&sample.to_le_bytes());
        }
    }
}

/// The first samples of the silence before `frame`, interleaved: what the
/// group before a filled place still had to give ([`ProgramFrame::tail`]).
/// `opened` and `order` are the channels of the output and their order.
pub(crate) fn tail(
    frame: &ProgramFrame,
    core_only: bool,
    opened: &[ChannelLoc],
    order: &[usize],
) -> Option<(Vec<u8>, u64)> {
    let tail = frame.tail()?;
    let samples = tail.samples();
    let silence = vec![0.0; samples];
    let (chans, pcm) = output_channels(tail, core_only);
    let pcm = fit_channels(opened, &chans, pcm, &silence);
    let mut bytes = Vec::new();
    interleave(&mut bytes, &pcm, order, samples);
    Some((bytes, samples as u64))
}

pub(crate) fn pcm_silence<E>(
    mut samples: u64,
    channels: usize,
    mut write: impl FnMut(&[u8]) -> Result<(), E>,
) -> Result<(), E> {
    let row = channels * size_of::<f32>();
    let bytes = [0; 4096];
    while samples > 0 {
        let count = samples.min((bytes.len() / row) as u64);
        write(&bytes[..count as usize * row])?;
        samples -= count;
    }
    Ok(())
}

/// WAVE channel mask bits in WAVE order.
///
/// Zero when the programme holds a location WAVE cannot name (the
/// surround-direct and wide pairs, the second LFE): a mask with fewer bits set
/// than there are channels is not a valid `WAVEFORMATEXTENSIBLE`, and zero is
/// the format's own way of saying the assignment is not stated.
///
/// With a mask of zero comes the warning that says why, for the caller to
/// pass on.
pub(crate) fn channel_mask(chans: &[ChannelLoc]) -> (u32, Option<String>) {
    let mask = chans.iter().fold(0, |a, c| a | c.wave_mask());
    if mask.count_ones() as usize == chans.len() {
        (mask, None)
    } else {
        let unnamed: Vec<&str> = chans
            .iter()
            .filter(|c| c.wave_mask() == 0)
            .map(|c| c.name())
            .collect();
        (
            0,
            Some(format!(
                "warning: WAVE has no channel mask bit for {}; writing an unassigned mask",
                unnamed.join(", ")
            )),
        )
    }
}

/// What an output of the channels `ordered` warns of before its samples,
/// where it states its channels at all (`states`; headerless samples carry
/// no mask to warn of): `whole`, the warning [`channel_mask`] gives the
/// output of all of them in one; or, `split` into a file of each channel,
/// the channels whose files carry no speaker bit.
pub(crate) fn mask_warning(
    ordered: &[ChannelLoc],
    whole: Option<String>,
    split: bool,
    states: bool,
) -> Option<String> {
    if !states {
        return None;
    }
    if !split {
        return whole;
    }
    let names: Vec<String> = ordered.iter().map(|c| c.name().to_string()).collect();
    let masks: Vec<u32> = ordered.iter().map(|c| c.wave_mask()).collect();
    crate::output::split_mask_warning(&names, &masks).map(|w| format!("warning: {w}"))
}

/// A container cut in its protection that a stream showed before it showed
/// that it carries EMDF: its frame, and what was wrong.
#[derive(Debug)]
struct HeldCut {
    frame: u64,
    message: String,
}

/// Frames of one kind a pass counts in full: the first `bound` of them kept
/// and the last, where the pass keeps a bound (round 8, P1).
#[derive(Debug, Default)]
struct Frames {
    count: u64,
    first: Vec<u64>,
    last: Option<u64>,
}

impl Frames {
    fn push(&mut self, frame: u64, bound: usize) {
        self.count += 1;
        if self.first.len() < bound {
            self.first.push(frame);
        }
        self.last = Some(frame);
    }
}

#[derive(Debug, Default)]
struct EmdfStats {
    frames_with_skip: u64,
    skip_bytes: u64,
    containers: u64,
    /// Frames whose skip fields held no parsable container. Skip fields may
    /// carry other data, so these are a fault only in a stream that carries
    /// EMDF; see [`EmdfStats::missing_containers`].
    container_errors: u64,
    /// Sync words inside payload bytes that did not start a container.
    false_syncs: u64,
    /// The first frame whose skip fields held no parsable container.
    first_missing: Option<u64>,
    /// The scanned substream declared a JOC extension in its `addbsi`, which
    /// rides in an EMDF container (TS 103 420 clause 8.3.1): it carries EMDF
    /// even when not one container opens.
    declares_joc: bool,
    payload_ids: BTreeMap<u32, u64>,
    /// What an object decode asks of every payload, asked here too.
    payloads: oadec_spatial::PayloadCheck,
    /// The frames whose skip fields held no container that opens and no cut
    /// one held (`held_frames`). Whether that is a fault is known at the end
    /// of the pass (`missing_containers`), and the findings are filed then.
    missing_frames: Frames,
    /// The frames whose skip fields held nothing but cut containers held:
    /// frames that lost their container unless the stream shows it carries
    /// EMDF, and that have it after all when it does (round 7, P2). They are
    /// counted and none is kept: a cut is held only while the stream has
    /// shown no EMDF, and once it shows it they are no longer frames that
    /// lost their container, so the findings never list one; a stream that
    /// never shows it lists no finding of the rule at all.
    held_frames: Frames,
    oamd_ok: u64,
    oamd_errors: u64,
    /// Payloads that parse and that an object output can make nothing of:
    /// without an object element, or of another programme than the first.
    oamd_unusable: u64,
    /// Elements whose declared size is not theirs, as `scan` counts them for TrueHD.
    oamd_stale_sizes: u64,
    /// Payloads of a syntax version other than 0, read with that syntax.
    oamd_other_versions: u64,
    /// Payloads with a reserved code read on past (size or divergence mode 3,
    /// and since round 7 trim codes, global trim mode 3, divergence code 0,
    /// zones 6 and 7).
    oamd_reserved_values: u64,
    /// Payloads with an element of a reserved id (round 7).
    oamd_unknown_elements: u64,
    /// Payloads with an element no output reads (round 7).
    oamd_unread_elements: u64,
    /// Payloads with padding or trim reserved bits that are not zero (round 7).
    oamd_padding: u64,
    /// Object gains other than unity, by decibel value, over updates that
    /// signalled one; the mutes counted apart, because table 28's default for
    /// an inactive object *is* a mute; and updates carrying a non-zero
    /// `object_size`. Both Dolby encoders drop these two fields, so an
    /// authored stream cannot carry either and only the wild can answer
    /// whether anything does.
    oamd_gain_size: oadec_emdf::oamd::GainSizeCounts,
    joc: u64,
    first_error: Option<String>,
    // JOC side information statistics
    joc_ok: u64,
    joc_errors: u64,
    /// JOC payloads whose `joc_ext_config_idx` is reserved (TS 103 420 table
    /// 49), counted apart from the payloads that would not parse.
    joc_reserved_ext: u64,
    joc_size_mismatch: u64,
    /// Fields of the OAMD and JOC payload configurations outside table 56 of
    /// TS 103 420, as far as `container::table_56_violations` enforces it.
    payload_config_violations: u64,
    /// The object total of the last OAMD payload that parsed: the bed, ISF
    /// and dynamic objects `complexity_index_type_a` of its frame has to equal.
    oamd_total: Option<usize>,
    /// Frames carrying auxiliary data user bits (clause 4.4.4), and how many
    /// bytes of them, and how many EMDF containers they hold. Annex H names
    /// `auxdata` as a place a container may be carried, next to the skip
    /// fields, so this is what says whether anything in the wild uses it.
    auxdata_frames: u64,
    auxdata_bytes: u64,
    containers_in_auxdata: u64,
    auxdata_overruns: u64,
    /// Containers found in the independent substream of a programme that also
    /// has dependent substreams. TS 103 420 clause 8.2 puts the container in
    /// the last dependent substream when one exists, so this should be zero;
    /// it is reported and never acted on, because an encoder that disagrees
    /// with the clause is worth knowing about.
    containers_in_independent: u64,
    joc_padding_nonzero: u64,
    joc_dmx: BTreeMap<u8, u64>,
    joc_objects: BTreeMap<usize, u64>,
    joc_bands: BTreeMap<usize, u64>,
    joc_absent_objects: u64,
    joc_sparse: u64,
    /// Objects that are sparse and steep at once.
    joc_sparse_steep: u64,
    joc_dense: u64,
    joc_two_dpoints: u64,
    joc_steep: u64,
    joc_fine: u64,
    joc_coarse: u64,
    /// The four temporal-interpolation branches of clause 6.6.5, pseudo-code 6,
    /// counted separately: slope smooth or steep crossed with one or two data
    /// points. Two of them have never been seen in any stream measured, and a
    /// total that only says "2 760 steep" cannot tell you which.
    joc_interp: BTreeMap<&'static str, u64>,
    /// The distribution of `joc_offset_ts`, the time slot a steep slope
    /// switches at.
    joc_offset_ts: BTreeMap<u8, u64>,
    /// The first frames carrying each rare branch, capped. Counts say whether a
    /// stream exercises a branch; these say where to cut a clip that does.
    joc_rare_frames: BTreeMap<&'static str, Vec<u64>>,
    joc_seq_zero: u64,
    /// The sequence counter of the first JOC payload and of the last one, and
    /// how many payloads after the first started again at 0 or did not follow
    /// the one before them (TS 103 420 clause 6.3.3.3).
    joc_seq_first: Option<u16>,
    joc_seq_last: Option<u16>,
    /// The JOC payloads since they were taken: those of one frame group.
    joc_seq_group: JocSeq,
    joc_seq_restarts: u64,
    joc_seq_gaps: u64,
    /// Which frames the JOC payloads speak for, and what the frame being
    /// scanned says of its own.
    joc_part: JocPart,
    joc_here: JocSeen,
    /// A payload of that frame said its number.
    joc_counted: bool,
    /// The frame being scanned is of the channels alone.
    channels_alone: bool,
    /// What the last frame scanned changed of the objects.
    joc_change: Option<JocChange>,
    joc_missing: u64,
    joc_changes: u64,
    joc_undeclared: u64,
    broken_containers: u64,
    /// What round 7 holds a container's syntax to (ETSI TS 102 366 Annex H),
    /// counted as filed: payloads whose duration takes more than two groups,
    /// payloads that set the reserved bit after their sample offset,
    /// containers whose fill is not zero, payloads of an id no table defines
    /// and of one oadec does not read, and containers whose length ends
    /// inside their protection block.
    duration_groups_over: u64,
    /// Frames that carry an OAMD or a JOC payload more than once, counted
    /// once for each of the two.
    payload_repeats: u64,
    reserved_bits: u64,
    fill_nonzero: u64,
    payloads_unknown: u64,
    payloads_unparsed: u64,
    protection_truncated: u64,
    /// Containers cut in their protection before the stream showed that it
    /// carries EMDF, by a container that opens or a frame that declares the
    /// JOC extension. Six bytes of a skip field that carries other data read
    /// as such a container by chance (`58 38 00 02 00 10`): they are named
    /// when the stream shows it carries EMDF, and are the false syncs they
    /// were before round 7 if it never does (round 7 fix, P2). The first of
    /// them are kept in full, as many as a rule lists (round 8, P1), and
    /// every one is counted (`held_count`), the last at its frame.
    held_cuts: Vec<HeldCut>,
    held_count: u64,
    held_last: Option<u64>,
    /// The records the pass walked over to mark the cuts of a frame that
    /// held nothing else and to name the cuts it held, counted in the tests:
    /// what holds the cost of a pass to the frames it reads (round 8, P1).
    #[cfg(test)]
    walked: u64,
    /// What the containers declare of their protection: a version, a key
    /// identifier and the lengths of two words. The words are not read.
    protection: crate::protection::ProtectionStats,
    joc_clipgain: BTreeMap<u32, u64>,
    /// Per clip gain bucket: the largest and the summed peak matrix
    /// coefficient, and how many payloads went in.
    joc_peak: BTreeMap<u32, (f64, f64, u64)>,
    /// The clip gain of the payload the last scan saw, so the caller can pair
    /// it with the decoded samples of the same frame.
    last_clipgain: Option<f64>,
}

impl EmdfStats {
    /// The records of one kind a pass keeps in full beyond its counters, for
    /// a pass that lists `max_per_rule` findings of a rule: as many as it
    /// lists (round 8, P1). The cuts held and the frames that lost their
    /// container are bounded by it. A pass that lists every finding
    /// (`--max-per-rule 0`) keeps every record, as it did before round 8:
    /// a finding past a bound cannot be counted without being listed.
    pub(crate) const fn kept_bound(max_per_rule: usize) -> Option<usize> {
        if max_per_rule == 0 {
            None
        } else {
            Some(max_per_rule)
        }
    }

    /// The records the pass keeps now: the cuts it holds, and the frames
    /// that lost their container (those that held a cut alone are counted
    /// and not kept, `held_frames`).
    fn kept(&self) -> (usize, usize) {
        (self.held_cuts.len(), self.missing_frames.first.len())
    }

    /// The frames that lost their container that the pass keeps, in order.
    #[cfg(test)]
    fn missing_frames(&self) -> Vec<u64> {
        self.first_missing_frames(usize::MAX)
    }

    /// The first `bound` of the frames that lost their container.
    fn first_missing_frames(&self, bound: usize) -> Vec<u64> {
        let first = &self.missing_frames.first;
        first[..first.len().min(bound)].to_vec()
    }

    /// Frames that lost their container: frames whose skip fields held no
    /// container that opens, in a stream in which containers do open or whose
    /// frames declare a JOC extension. Skip fields may carry other data, and two
    /// AC-3 clips of the corpus fill them in some 1 100 frames without a single
    /// container, so in a stream that carries no EMDF at all the count is not a
    /// fault; a stream whose containers are all broken still declares the
    /// extension, and its frames did lose their metadata. A container cut in
    /// its protection does not show that a stream carries EMDF: it is named
    /// only in a stream that has shown it by other means (`held_cuts`).
    fn missing_containers(&self) -> u64 {
        if self.containers > 0 || self.declares_joc {
            self.container_errors
        } else {
            0
        }
    }

    /// Files the frames that lost their container, at the end of the pass:
    /// a frame whose skip fields held no container is a fault where the
    /// stream carries EMDF, and whether it does is known only then. The
    /// containers cut in their protection still held then were read in a
    /// stream that never showed it carries EMDF, and are false syncs.
    fn file_missing(&mut self, diag: &mut Diag) {
        self.false_syncs += self.held_count;
        self.held_cuts.clear();
        self.held_count = 0;
        self.held_last = None;
        if self.missing_containers() > 0 {
            let bound = Self::kept_bound(diag.max_per_rule()).unwrap_or(usize::MAX);
            let message = || "no EMDF container that opens in the skip fields".to_string();
            let first = self.first_missing_frames(bound);
            for &frame in &first {
                diag.add(RuleId::EmdfMissingContainer, frame_at(frame), 1, message);
            }
            // the frames past those kept are counted, and none is listed:
            // the rule has listed as many as it lists; the last of them is
            // where it last fired
            let total = self.missing_frames.count + self.held_frames.count;
            let last = self.missing_frames.last.max(self.held_frames.last);
            if let Some(last) = last {
                for _ in first.len() as u64..total {
                    diag.add(RuleId::EmdfMissingContainer, frame_at(last), 1, message);
                }
            }
        }
    }

    /// Names a container cut in its protection at its frame: an error, and
    /// its payloads are not used (round 7, P2). The message is made only
    /// where it is said: in the first error, or in a finding listed.
    fn name_cut(&mut self, frame: u64, message: impl FnOnce() -> String, diag: &mut Diag) {
        self.protection_truncated += 1;
        let at = frame_at(frame);
        if self.first_error.is_none() {
            let message = message();
            self.first_error = Some(format!("frame {frame}: {message}"));
            diag.add(RuleId::EmdfProtectionTruncated, at, 1, || message);
        } else {
            diag.add(RuleId::EmdfProtectionTruncated, at, 1, message);
        }
    }

    /// Names the cut containers held so far, now that the stream has shown
    /// it carries EMDF; a frame whose skip fields held nothing else has its
    /// container after all, and did not lose one.
    fn name_held_cuts(&mut self, diag: &mut Diag) {
        if self.held_count == 0 {
            return;
        }
        if self.held_frames.count > 0 {
            self.container_errors -= self.held_frames.count;
            self.held_frames = Frames::default();
            self.first_missing = self.missing_frames.first.first().copied();
        }
        let count = std::mem::take(&mut self.held_count);
        let last = self.held_last.take();
        let kept = std::mem::take(&mut self.held_cuts);
        let named = kept.len() as u64;
        for held in kept {
            #[cfg(test)]
            {
                self.walked += 1;
            }
            self.name_cut(held.frame, || held.message, diag);
        }
        // The cuts past those kept are named and counted, and none is
        // listed: the first kept are as many as a rule lists. They are
        // placed at the last, where the rule last fired.
        if let Some(last) = last {
            for _ in named..count {
                #[cfg(test)]
                {
                    self.walked += 1;
                }
                self.name_cut(
                    last,
                    || "a container cut in its protection, one of those not kept".to_string(),
                    diag,
                );
            }
        }
    }

    /// Holds a container cut in its protection at `frame` until the stream
    /// shows whether it carries EMDF, keeping the first `bound` in full.
    fn hold_cut(&mut self, frame: u64, message: impl FnOnce() -> String, bound: usize) {
        self.held_count += 1;
        if self.held_cuts.len() < bound {
            self.held_cuts.push(HeldCut {
                frame,
                message: message(),
            });
        }
        self.held_last = Some(frame);
    }

    /// Records where a rare syntax branch occurred, up to a cap: the counts
    /// answer "does anything use this", the frame numbers answer "where do I
    /// cut a clip that does".
    fn note_rare(&mut self, what: &'static str, frame: u64) {
        let seen = self.joc_rare_frames.entry(what).or_default();
        if seen.len() < 64 && seen.last() != Some(&frame) {
            seen.push(frame);
        }
    }

    /// The pass over the skip fields of frame `frame_index`, whose
    /// substream declares the JOC extension or not (`declares_joc`): a
    /// stream that declared it in a frame carries EMDF from that frame on,
    /// whatever the frames after it declare. What `verify` asks of every
    /// frame, and the fuzz target of the pass with it
    /// ([`emdf_scan_frames`]). `seen` is what the frame says of itself.
    fn scan_frame(
        &mut self,
        frame_index: u64,
        skip_fields: &[Vec<u8>],
        seen: JocSeen,
        diag: &mut Diag,
    ) {
        let declares_joc = seen.declares;
        if seen.sound && declares_joc && !self.declares_joc && !self.joc_part.began() {
            self.forget_the_channels_before();
        }
        // where the objects have ended a frame owes no container
        self.channels_alone = seen.sound
            && self.joc_part.ends_at(&seen)
            && joc_place_at_a_glance(skip_fields).0.payloads == 0;
        let carries_emdf = declares_joc || self.declares_joc && !self.channels_alone;
        self.joc_here = seen;
        self.joc_counted = false;
        let lost_containers = self.container_errors;
        self.scan(frame_index, skip_fields, carries_emdf, diag);
        self.declares_joc |= declares_joc;
        self.follow_joc(frame_index, self.container_errors > lost_containers, diag);
    }

    /// The stream declares JOC from here on: the frames before were channels
    /// alone, and owed no container, unless one opened in them.
    fn forget_the_channels_before(&mut self) {
        if self.containers == 0 {
            self.container_errors = self.held_frames.count;
            self.missing_frames = Frames::default();
            self.first_missing = None;
        }
    }

    /// What the payload of the frame just scanned, or the want of one, says of
    /// the objects.
    fn follow_joc(&mut self, frame_index: u64, lost_container: bool, diag: &mut Diag) {
        let at = frame_at(frame_index);
        let seen = std::mem::take(&mut self.joc_here);
        let undeclared = seen.payload && seen.sound && !seen.declares;
        let (group, change) = self.joc_part.take(seen);
        self.joc_change = change;
        if undeclared {
            self.joc_undeclared += 1;
            let message = "a JOC payload and no JOC extension in addbsi";
            diag.add(RuleId::JocUndeclared, at, 1, || message.to_string());
            self.first_error
                .get_or_insert_with(|| format!("frame {frame_index}: {message}"));
        }
        // a frame that lost its whole container is filed for that
        if group == JocGroup::Lost && !lost_container {
            self.joc_missing += 1;
            let message = "no JOC payload in the EMDF container of the frame";
            diag.add(RuleId::JocMissingPayload, at, 1, || message.to_string());
            self.first_error
                .get_or_insert_with(|| format!("frame {frame_index}: {message}"));
        }
        if let Some(change) = change {
            self.joc_changes += 1;
            diag.add(RuleId::JocProgramChange, at, 1, || change.to_string());
            self.first_error
                .get_or_insert_with(|| format!("frame {frame_index}: {change}"));
        }
        // a payload that is not there, or is not read, had its number
        self.joc_seq_last = match group {
            JocGroup::Channels => None,
            _ if !self.joc_counted => self.joc_seq_last.map(Joc::seq_count_after),
            _ => self.joc_seq_last,
        };
    }

    fn scan(
        &mut self,
        frame_index: u64,
        skip_fields: &[Vec<u8>],
        declares_emdf: bool,
        diag: &mut Diag,
    ) {
        let at = frame_at(frame_index);
        let bound = Self::kept_bound(diag.max_per_rule()).unwrap_or(usize::MAX);
        self.last_clipgain = None;
        if declares_emdf {
            self.name_held_cuts(diag);
        }
        let total: usize = skip_fields.iter().map(Vec::len).sum();
        if total == 0 {
            // A substream that declares the JOC extension carries a container in
            // every frame, so a frame with no skip field at all has lost one.
            // Returning here left that loss unreported (R7F1). A frame of a
            // stream that carries no EMDF has lost nothing.
            if declares_emdf {
                self.container_errors += 1;
                self.missing_frames.push(frame_index, bound);
                self.first_missing.get_or_insert(frame_index);
            }
            return;
        }
        self.frames_with_skip += 1;
        self.skip_bytes += total as u64;
        let data = container::joined(skip_fields);
        // A frame carries one EMDF container (ETSI TS 103 420 clause 8.2), but
        // its payload bytes may hold the sync word again. A candidate that does
        // not parse is such a false sync, not a broken container; only a frame
        // that yields no container at all is a failure.
        let mut found = false;
        // a cut held in this frame: the frame held nothing else if no
        // container opens in it either
        let mut held_here = false;
        // where the last container ended, and the sync words that stand in the
        // place of another
        let (mut end, mut broken) = (0, 0u64);
        // how many Object Audio Metadata and JOC payloads the frame's
        // containers carry: one each at most (TS 103 420, Table 55)
        let mut carried = [0usize; 2];
        for (place, candidate) in container::candidates(&data) {
            match candidate {
                Ok((c, declared)) => {
                    // the length counts neither the sync word nor itself
                    end = place + declared + 4;
                    self.containers += 1;
                    found = true;
                    for p in &c.payloads {
                        match p.id {
                            PAYLOAD_ID_OAMD => carried[0] += 1,
                            PAYLOAD_ID_JOC => carried[1] += 1,
                            _ => {}
                        }
                    }
                    self.name_held_cuts(diag);
                    // What the container declares of itself. None of it is a
                    // fault of the stream; each says something of where the
                    // stream comes from, and is counted until a count of
                    // streams says what it is worth.
                    let changed = self.protection.take(&c);
                    if c.version != 0 {
                        diag.add(RuleId::EmdfSyntaxVersion, at, 1, || {
                            format!("emdf_version {}", c.version)
                        });
                    }
                    if c.protection.primary_code == 0 {
                        diag.add(RuleId::EmdfProtectionReserved, at, 1, || {
                            "primary protection length coded 00".to_string()
                        });
                    }
                    // What round 7 holds the syntax to: each says something
                    // the clause does not allow or does not define, and the
                    // container is read on as before.
                    if c.fill_nonzero {
                        self.fill_nonzero += 1;
                        diag.add(RuleId::EmdfContainerPadding, at, 1, || {
                            "a bit of the fill after the container is not zero".to_string()
                        });
                    }
                    for p in &c.payloads {
                        if p.config.sample_offset_reserved_set {
                            self.reserved_bits += 1;
                            diag.add(RuleId::EmdfReservedBit, at, 1, || {
                                format!("payload {}: the reserved bit after smploffst is set", p.id)
                            });
                        }
                        if let Some(groups) = p.config.duration_groups
                            && groups > container::DURATION_MAX_GROUPS
                        {
                            self.duration_groups_over += 1;
                            diag.add(RuleId::EmdfDurationGroups, at, 1, || {
                                format!("payload {}: duration in {groups} groups", p.id)
                            });
                        }
                        if !container::payload_id_is_defined(p.id) {
                            self.payloads_unknown += 1;
                            diag.add(RuleId::EmdfPayloadUnknown, at, 1, || {
                                format!("payload id {}", p.id)
                            });
                        } else if container::payload_id_is_unread(p.id) {
                            self.payloads_unparsed += 1;
                            diag.add(RuleId::EmdfPayloadUnparsed, at, 1, || {
                                format!("payload id {}", p.id)
                            });
                        }
                    }
                    if changed {
                        diag.add(RuleId::EmdfProtectionChanged, at, 1, || {
                            format!(
                                "key_id {}, protection words of {} and {} bytes",
                                c.key_id,
                                c.protection.primary.len(),
                                c.protection.secondary.len()
                            )
                        });
                    }
                    // TS 103 420 table 56 fixes most of the configuration of
                    // the OAMD and JOC payloads
                    let mut violations: Vec<String> = Vec::new();
                    for p in &c.payloads {
                        for v in container::table_56_violations(p.id, &p.config) {
                            violations.push(format!("payload {}: {v}", p.id));
                        }
                    }
                    if let Some(v) = container::table_56_group_violation(&c) {
                        violations.push(format!(
                            "payloads {PAYLOAD_ID_OAMD} and {PAYLOAD_ID_JOC}: {v}"
                        ));
                    }
                    self.payload_config_violations += violations.len() as u64;
                    for v in &violations {
                        diag.add(RuleId::EmdfPayloadConfig, at, 1, || v.clone());
                    }
                    if self.first_error.is_none()
                        && let Some(v) = violations.first()
                    {
                        self.first_error = Some(format!("frame {frame_index}: {v}"));
                    }
                    for p in &c.payloads {
                        *self.payload_ids.entry(p.id).or_default() += 1;
                        if p.id == PAYLOAD_ID_JOC {
                            self.joc += 1;
                            self.joc_seq_group.payloads += 1;
                            let first = !std::mem::replace(&mut self.joc_here.payload, true);
                            match Joc::parse(&p.data, SparseReading::default()) {
                                Ok(j) => {
                                    self.joc_ok += 1;
                                    let fits = j.size_ok(p.data.len());
                                    if fits && first {
                                        self.joc_here.shape = Some(j.header().into());
                                        self.joc_here.used = true;
                                    }
                                    if !fits {
                                        self.joc_size_mismatch += 1;
                                        diag.add(RuleId::JocSizeMismatch, at, 1, || {
                                            format!(
                                                "a JOC payload of {} bytes is not the size its syntax takes",
                                                p.data.len()
                                            )
                                        });
                                    }
                                    if !j.padding_zero {
                                        self.joc_padding_nonzero += 1;
                                    }
                                    *self.joc_dmx.entry(j.dmx_config).or_default() += 1;
                                    *self.joc_objects.entry(j.num_objects).or_default() += 1;
                                    let bucket = (j.clipgain * 1000.0).round() as u32;
                                    *self.joc_clipgain.entry(bucket).or_default() += 1;
                                    self.last_clipgain = Some(j.clipgain);
                                    // Clause 6.3.3.2 defines the clip gain but
                                    // never says what a decoder does with it.
                                    // If it exists to keep the matrix inside
                                    // its quantized range, then the peak
                                    // coefficient times the clip gain should
                                    // sit near the ceiling whenever the gain
                                    // is not 1; this records the evidence.
                                    let peak = joc_peak(&j);
                                    let e = self.joc_peak.entry(bucket).or_insert((0.0, 0.0, 0));
                                    e.0 = e.0.max(peak);
                                    e.1 += peak;
                                    e.2 += 1;
                                    if j.seq_count == 0 {
                                        self.joc_seq_zero += 1;
                                        // clause 6.3.3.3: the first frame of
                                        // the bitstream, or the first after a
                                        // splice. Where they are is what a cut
                                        // between two of them needs.
                                        self.note_rare("seq-count-zero", frame_index);
                                    }
                                    // the same clause: the counter goes up
                                    // by one from frame to frame
                                    match self.joc_seq_last {
                                        // the counter of a payload that is not
                                        // used is not read either
                                        _ if !fits => {}
                                        None => {
                                            self.joc_seq_first.get_or_insert(j.seq_count);
                                        }
                                        Some(_) if j.seq_count == 0 => {
                                            self.joc_seq_restarts += 1;
                                            diag.add(RuleId::JocSequenceRestart, at, 1, || {
                                                "joc_seq_count 0 after the first payload"
                                                    .to_string()
                                            });
                                        }
                                        Some(before)
                                            if j.seq_count != Joc::seq_count_after(before) =>
                                        {
                                            self.joc_seq_gaps += 1;
                                            diag.add(RuleId::JocSequenceGap, at, 1, || {
                                                format!(
                                                    "joc_seq_count {} after {before}",
                                                    j.seq_count
                                                )
                                            });
                                        }
                                        Some(_) => {}
                                    }
                                    if fits {
                                        self.joc_seq_last = Some(j.seq_count);
                                        self.joc_counted = true;
                                        self.joc_seq_group.add(j.seq_count);
                                    }
                                    for o in &j.objects {
                                        match o {
                                            None => self.joc_absent_objects += 1,
                                            Some(o) => {
                                                *self.joc_bands.entry(o.num_bands).or_default() +=
                                                    1;
                                                if o.sparse {
                                                    self.joc_sparse += 1;
                                                    self.note_rare("sparse", frame_index);
                                                    // the combination is what
                                                    // the one unexplained frame
                                                    // has, and a clip that
                                                    // carries more of them is
                                                    // what turns an anomaly of
                                                    // one into a measurement
                                                    if o.slope == Slope::Steep {
                                                        self.joc_sparse_steep += 1;
                                                        self.note_rare(
                                                            "sparse-and-steep",
                                                            frame_index,
                                                        );
                                                    }
                                                } else {
                                                    self.joc_dense += 1;
                                                }
                                                if o.num_dpoints == 2 {
                                                    self.joc_two_dpoints += 1;
                                                    self.note_rare("two-data-points", frame_index);
                                                }
                                                if o.slope == Slope::Steep {
                                                    self.joc_steep += 1;
                                                }
                                                if o.quant_idx == 1 {
                                                    self.joc_fine += 1;
                                                } else {
                                                    self.joc_coarse += 1;
                                                    self.note_rare("coarse", frame_index);
                                                }
                                                let branch = match (o.slope, o.num_dpoints) {
                                                    (Slope::Smooth, 1) => "smooth-1",
                                                    (Slope::Smooth, _) => "smooth-2",
                                                    (Slope::Steep, 1) => "steep-1",
                                                    (Slope::Steep, _) => "steep-2",
                                                };
                                                *self.joc_interp.entry(branch).or_default() += 1;
                                                if branch != "smooth-1" {
                                                    self.note_rare(branch, frame_index);
                                                }
                                                for ts in o.offset_ts.iter().take(o.num_dpoints) {
                                                    *self.joc_offset_ts.entry(*ts).or_default() +=
                                                        1;
                                                }
                                            }
                                        }
                                    }
                                }
                                Err(JocError::ExtConfig(ext)) => {
                                    self.joc_reserved_ext += 1;
                                    if first {
                                        // read through and refused: the
                                        // header is intact
                                        self.joc_here.shape =
                                            JocHeader::parse(&p.data).ok().map(Into::into);
                                    }
                                    diag.add(RuleId::JocReservedExtConfig, at, 1, || {
                                        format!("joc_ext_config_idx {ext} is reserved")
                                    });
                                    if self.first_error.is_none() {
                                        self.first_error = Some(format!(
                                            "frame {frame_index}: joc_ext_config_idx {ext} is reserved"
                                        ));
                                    }
                                }
                                Err(e) => {
                                    self.joc_errors += 1;
                                    diag.add(RuleId::JocParse, at, 1, || e.to_string());
                                    if self.first_error.is_none() {
                                        self.first_error =
                                            Some(format!("frame {frame_index}: JOC: {e}"));
                                    }
                                }
                            }
                        }
                        if p.id == PAYLOAD_ID_OAMD {
                            match Oamd::parse(&p.data) {
                                Ok(oamd) => {
                                    self.oamd_ok += 1;
                                    // A payload that parses is not yet one an
                                    // object output can use: its timeline
                                    // refuses one without an object element
                                    // and one of another programme, and counts
                                    // it against what it delivers.
                                    if let Err(e) = self.payloads.take(&oamd) {
                                        self.oamd_unusable += 1;
                                        diag.add(RuleId::OamdUnusable, at, 1, || e.to_string());
                                        if self.first_error.is_none() {
                                            self.first_error =
                                                Some(format!("frame {frame_index}: OAMD: {e}"));
                                        }
                                    }
                                    for element in oamd.elements.iter().filter(|e| !e.size_ok) {
                                        self.oamd_stale_sizes += 1;
                                        diag.add(RuleId::OamdStaleSize, at, 1, || {
                                            format!(
                                                "element {} declares a size that is not its own",
                                                element.id
                                            )
                                        });
                                    }
                                    if !oamd.version_is_known() {
                                        self.oamd_other_versions += 1;
                                        diag.add(RuleId::OamdVersion, at, 1, || {
                                            format!("oa_md_version_bits {}", oamd.version)
                                        });
                                    }
                                    let reserved = oamd.reserved_values();
                                    if !reserved.is_empty() {
                                        self.oamd_reserved_values += 1;
                                        diag.add(RuleId::OamdReservedValue, at, 1, || {
                                            crate::scan::reserved_text(reserved)
                                        });
                                    }
                                    let texts = crate::scan::unread_texts(&oamd);
                                    if let Some(text) = texts.unknown {
                                        self.oamd_unknown_elements += 1;
                                        diag.add(RuleId::OamdUnknownElement, at, 1, || text);
                                    }
                                    if let Some(text) = texts.unread {
                                        self.oamd_unread_elements += 1;
                                        diag.add(RuleId::OamdUnreadElement, at, 1, || text);
                                    }
                                    if let Some(text) = texts.padding {
                                        self.oamd_padding += 1;
                                        diag.add(RuleId::OamdPadding, at, 1, || text);
                                    }
                                    let program = &oamd.program;
                                    self.oamd_total = Some(
                                        program.bed_objects()
                                            + program.isf_objects()
                                            + program.dynamic_objects,
                                    );
                                    let counts = oamd.gain_and_size_counts();
                                    if !counts.gains_db.is_empty() {
                                        self.note_rare("oamd-object-gain", frame_index);
                                    }
                                    if counts.sized > 0 {
                                        self.note_rare("oamd-object-size", frame_index);
                                    }
                                    self.oamd_gain_size.add(&counts);
                                }
                                Err(e) => {
                                    self.oamd_errors += 1;
                                    diag.add(RuleId::OamdParse, at, 1, || e.to_string());
                                    if self.first_error.is_none() {
                                        self.first_error =
                                            Some(format!("frame {frame_index}: OAMD: {e}"));
                                    }
                                }
                            }
                        }
                    }
                }
                // Every payload is whole and the length ends inside the
                // protection: the frame has its container, which is not one
                // that opens, and its payloads are not used (round 7, P2).
                // In a stream that has not shown it carries EMDF it may be
                // six bytes of other data, and is held until it does.
                Err(cut @ ContainerError::ProtectionTruncated(_)) => {
                    if self.containers > 0 || declares_emdf {
                        found = true;
                        self.name_cut(frame_index, || cut.to_string(), diag);
                    } else {
                        self.hold_cut(frame_index, || cut.to_string(), bound);
                        held_here = true;
                    }
                }
                Err(_) => {
                    self.false_syncs += 1;
                    broken += u64::from(stands_after(&data, end, place));
                }
            }
        }
        // a frame with no container that opens is filed for that alone
        if found && broken > 0 {
            self.broken_containers += broken;
            let message = "a second EMDF container in the skip fields does not open";
            diag.add(RuleId::EmdfBrokenContainer, at, broken, || {
                message.to_string()
            });
            self.first_error
                .get_or_insert_with(|| format!("frame {frame_index}: {message}"));
        }
        for (n, name) in carried.into_iter().zip(["Object Audio Metadata", "JOC"]) {
            if n > 1 {
                self.payload_repeats += 1;
                diag.add(RuleId::EmdfPayloadFrequency, at, 1, || {
                    format!("{n} {name} payloads in one syncframe")
                });
            }
        }
        if !found && !self.channels_alone {
            self.container_errors += 1;
            // a fault only if the stream turns out to carry EMDF, which is known
            // at the end of the pass (`missing_containers`); a frame whose cut
            // is held has its container after all if it does (round 8, P1:
            // the frame is marked at once, where every cut held was walked)
            #[cfg(test)]
            {
                self.walked += 1;
            }
            if held_here {
                // counted, not kept: a frame of this kind is never listed
                // (`held_frames`)
                self.held_frames.push(frame_index, 0);
            } else {
                self.missing_frames.push(frame_index, bound);
            }
            self.first_missing.get_or_insert(frame_index);
        }
    }
}

fn coverage_list(c: &Coverage) -> Vec<&'static str> {
    let mut v = Vec::new();
    if c.coupling {
        v.push("coupling");
    }
    if c.enhanced_coupling {
        v.push("enhanced-coupling");
    }
    if c.spectral_extension {
        v.push("spectral-extension");
    }
    if c.aht {
        v.push("aht");
    }
    if c.transient_pre_noise {
        v.push("transient-pre-noise");
    }
    if c.block_switching {
        v.push("block-switching");
    }
    if c.dither {
        v.push("dither");
    }
    if c.delta_allocation {
        v.push("delta-allocation");
    }
    if c.skip_fields {
        v.push("skip-fields");
    }
    if c.mantissa_code_above_range {
        v.push("mantissa-code-above-range");
    }
    if c.rematrixing {
        v.push("rematrixing");
    }
    v
}

fn merge(into: &mut Coverage, c: &Coverage) {
    into.coupling |= c.coupling;
    into.enhanced_coupling |= c.enhanced_coupling;
    into.spectral_extension |= c.spectral_extension;
    into.aht |= c.aht;
    into.transient_pre_noise |= c.transient_pre_noise;
    into.block_switching |= c.block_switching;
    into.dither |= c.dither;
    into.delta_allocation |= c.delta_allocation;
    into.skip_fields |= c.skip_fields;
    into.rematrixing |= c.rematrixing;
    into.mantissa_code_above_range |= c.mantissa_code_above_range;
}

/// What one substream of a programme carried, for the substreams that are
/// parsed but whose audio does not reach the output.
#[derive(Debug, Default)]
struct SubStats {
    frames: u64,
    /// What the frames of the substream broke, by rule.
    breaches: BTreeMap<RuleId, u64>,
    decode_errors: u64,
    crc_failures: u64,
    tail_overruns: u64,
    /// Smallest and largest number of bits of a frame the parser left unread.
    /// A well-formed frame is consumed nearly to its end, so a systematic
    /// misparse of syntax that has never run shows up here as wild or negative
    /// slack long before it shows up as bad audio.
    slack_bits: Option<(i64, i64)>,
    first_error: Option<String>,
    header: Option<FrameHeader>,
    /// Channel locations, from the custom channel map or from `acmod`.
    locations: Vec<ChannelLoc>,
    /// Every distinct `chanmap` seen, so a mid-stream change is visible.
    chanmaps: BTreeMap<u16, u64>,
    lfe_implied: u64,
}

/// What a pass over the skip fields of a run of frames came to
/// ([`emdf_scan_frames`]).
#[doc(hidden)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EmdfScanSummary {
    /// Containers that opened.
    pub containers: u64,
    /// Containers cut in their protection, named.
    pub protection_truncated: u64,
    /// Candidates that turned out not to be containers.
    pub false_syncs: u64,
    /// Frames whose skip fields held no container that opens.
    pub container_errors: u64,
    /// Of those, the ones that are a fault: the stream carries EMDF.
    pub missing_containers: u64,
    /// The most cuts held, and the most frames that lost their container
    /// kept, at the end of any frame.
    pub most_kept: (usize, usize),
    /// What the pass keeps of a kind at most, for its limit (`None`: every
    /// record).
    pub bound: Option<usize>,
    /// The findings filed and the counters agree.
    pub agree: bool,
}

/// A pass over the skip fields of `frames`, a frame each from frame 0 (its
/// skip fields, and whether it declares the JOC extension), listing
/// `max_per_rule` findings a rule and filed to the end, as `verify` makes
/// it of an E-AC-3 substream: the entry point of the fuzz target
/// `emdf_scan_frames` (round 8, P1). Not an interface.
#[doc(hidden)]
#[must_use]
pub fn emdf_scan_frames(frames: &[(Vec<Vec<u8>>, bool)], max_per_rule: usize) -> EmdfScanSummary {
    let mut stats = EmdfStats::default();
    let mut diag = Diag::new(max_per_rule);
    let mut most_kept = (0, 0);
    for (frame, (skip, declares)) in frames.iter().enumerate() {
        let seen = JocSeen {
            declares: *declares,
            sound: true,
            ..JocSeen::default()
        };
        stats.scan_frame(frame as u64, skip, seen, &mut diag);
        let (held, missing) = stats.kept();
        most_kept = (most_kept.0.max(held), most_kept.1.max(missing));
    }
    stats.file_missing(&mut diag);
    let summary = (
        stats.containers,
        stats.protection_truncated,
        stats.false_syncs,
        stats.container_errors,
        stats.missing_containers(),
    );
    let pass = Pass {
        emdf: stats,
        diag,
        ..Pass::default()
    };
    EmdfScanSummary {
        containers: summary.0,
        protection_truncated: summary.1,
        false_syncs: summary.2,
        container_errors: summary.3,
        missing_containers: summary.4,
        most_kept,
        bound: EmdfStats::kept_bound(max_per_rule),
        agree: disagreement(&pass, 0, 0).is_none(),
    }
}

/// Summary of a full pass over a stream.
#[derive(Debug, Default)]
pub(crate) struct Pass {
    frames: u64,
    /// What the frames of the independent substream broke of the
    /// constraints of TS 102 366, by rule (`oadec_eac3::Breach`).
    breaches: BTreeMap<RuleId, u64>,
    /// The order of the substreams, followed frame by frame.
    order: SubstreamOrder,
    /// The rate, channels and sample rate a disc is judged by.
    disc: DiscFit,
    /// What the profiles of `--require-profile` are judged by.
    profile: ProfileFit,
    independent: u64,
    dependent: u64,
    substreams: BTreeMap<(u8, u8), u64>,
    /// The dependent substreams of the programme, keyed by
    /// `(strmtyp, substreamid)`.
    subs: BTreeMap<(u8, u8), SubStats>,
    /// What assembling the programme found.
    program: oadec_eac3::ProgramStats,
    /// The programme's channels and where each comes from.
    layout: Option<oadec_eac3::ProgramLayout>,
    /// Whether the decode follows a change of the channels or the sampling
    /// frequency, which is then no fault of what it delivers.
    follows: bool,
    /// The channels of the core of the first group, where they are what a
    /// decode delivers and keeps (`--core-only`).
    core: Option<Vec<ChannelLoc>>,
    /// Where the sampling frequency of the programme changed.
    rates: Rates,
    samples: u64,
    decode_errors: u64,
    crc_failures: u64,
    tail_overruns: u64,
    first_error: Option<String>,
    /// The first problem that is a fault of a delivery: `first_error` less the
    /// conformance findings a delivery does not fail on (see `findings`).
    first_fault: Option<String>,
    /// Frames whose `complexity_index_type_a` breaks TS 103 420 clause 8.3.2.2.
    complexity_mismatches: u64,
    /// The first frame's `bsi` of the substream that carries the EMDF
    /// container, whose `addbsi` holds the extension of TS 103 420 clause 8.3
    /// (clause 8.3.1): the last dependent substream when there is one.
    metadata_bsi: Option<oadec_eac3::Bsi>,
    coverage: Coverage,
    emdf: EmdfStats,
    /// The findings of the pass by rule: every counter above that is a check
    /// of `verify`, filed where it was raised.
    diag: Diag,
    first: Option<(FrameHeader, oadec_eac3::Bsi)>,
    dialnorm: BTreeMap<u8, u64>,
    /// What the frames of the first programme say of its downmix to two
    /// channels, and how many say each; a frame that says none is in none.
    downmix: BTreeMap<oadec_eac3::Downmix, u64>,
    aht_frames: u64,
    spx_frames: u64,
    ecpl_frames: u64,
    tpnp_frames: u64,
    /// Frames in which a delta bit allocation segment reached the masking
    /// curve; carrying the fields with "perform no delta" does not count.
    dba_frames: u64,
    /// Every transient pre-noise parameter set, for the evidence tooling.
    transients: Vec<(u64, usize, usize, usize)>,
    /// Per clip gain bucket: the largest and the summed peak sample of the
    /// decoded core, and how many frames went in.
    core_peak: BTreeMap<u32, (f64, f64, u64)>,
    /// Frames whose JOC payload carries a clip gain other than 1, for the
    /// evidence tooling.
    clipgains: Vec<(u64, f64)>,
    /// Frames whose core came with its samples. A pass that reads a stream
    /// and does not listen to it makes none.
    heard: u64,
    /// Frames of the independent substream that would not decode and came
    /// as silence in their place, and the first of them.
    concealed: u64,
    crc_concealed: u64,
    crc_concealed_delivered: u64,
    /// Syncframes concealed because their own header does not read, which
    /// are sync errors and not failed checksums.
    headers_lost: u64,
    input_crc_failures: u64,
    syntax_concealed: u64,
    first_syntax_concealed: Option<u64>,
    /// The programme whose decode the experimental decorrelation was on
    /// for (`--decorrelate`); `None` with it off, and then nothing is said
    /// of it.
    decorrelating: Option<u8>,
    /// What it did ([`ProgramDecoder::decorrelation`]).
    decorrelated: Vec<(oadec_eac3::DecorrelationStatus, u64)>,
    /// The sequence counter of the JOC payloads, and where frame groups are
    /// missing.
    joc_counter: JocCounter,
    missing: MissingList,
    /// Where bytes were skipped that no frame group came after yet, and how
    /// many: one entry for those between two groups.
    skipped_at: VecDeque<(u64, u64)>,
    /// The output has ended before the stream ([`Group::end_output`]).
    ended: bool,
}

/// What the frames of a stream say of its downmix to two channels, and how
/// many say each: the preferred downmix and the four levels by tables D.1.1
/// to D.1.5 of TS 102 366, and the codes they stand in the stream as. A level
/// is null where the stream does not say it, and where it says a code the
/// tables reserve, which `codes` then has.
fn downmix_json(said: &BTreeMap<oadec_eac3::Downmix, u64>) -> serde_json::Value {
    use oadec_eac3::Downmix;
    said.iter()
        .map(|(d, frames)| {
            json!({
                "frames": frames,
                "preferred": d.preferred.map(Downmix::preferred_name),
                "ltrt_centre_db": d.ltrt_centre.map(Downmix::centre_db),
                "ltrt_surround_db": d.ltrt_surround.and_then(Downmix::surround_db),
                "loro_centre_db": d.loro_centre.map(Downmix::centre_db),
                "loro_surround_db": d.loro_surround.and_then(Downmix::surround_db),
                "codes": {
                    "dmixmod": d.preferred,
                    "ltrtcmixlev": d.ltrt_centre,
                    "ltrtsurmixlev": d.ltrt_surround,
                    "lorocmixlev": d.loro_centre,
                    "lorosurmixlev": d.loro_surround,
                },
            })
        })
        .collect()
}

/// The same in a line: each thing said, and the frames that say it.
fn downmix_text(said: &BTreeMap<oadec_eac3::Downmix, u64>) -> String {
    use oadec_eac3::Downmix;
    if said.is_empty() {
        return "none said".to_owned();
    }
    let levels = |name: &str, centre: Option<u8>, surround: Option<u8>| {
        let mut words = Vec::new();
        if let Some(code) = centre {
            words.push(format!("centre {} dB", Downmix::centre_db(code)));
        }
        if let Some(code) = surround {
            words.push(match Downmix::surround_db(code) {
                Some(db) => format!("surround {db} dB"),
                None => format!("surround reserved ({code})"),
            });
        }
        (!words.is_empty()).then(|| format!("{name} {}", words.join(" ")))
    };
    said.iter()
        .map(|(d, frames)| {
            let preferred = d.preferred.map(|code| match code {
                0 => "no downmix preferred".to_owned(),
                1 | 2 => format!("{} preferred", Downmix::preferred_name(code)),
                _ => format!("preferred downmix reserved ({code})"),
            });
            let parts: Vec<String> = [
                preferred,
                levels("Lt/Rt", d.ltrt_centre, d.ltrt_surround),
                levels("Lo/Ro", d.loro_centre, d.loro_surround),
            ]
            .into_iter()
            .flatten()
            .collect();
            format!("{} x{frames}", parts.join(", "))
        })
        .collect::<Vec<_>>()
        .join("; ")
}

/// Folds what one substream of a group carried into [`SubStats`].
///
/// The bit slack is the point. Clause E.1.3.1 syntax that only dependent
/// substreams carry -- `chanmape`, `chanmap`, and the branches guarded on
/// `strmtyp` -- never ran on real material until this pass reached it, because
/// the filter that used to sit here dropped the frame before it was parsed at
/// all. A single bit wrong there does not give a slightly wrong frame:
/// `Frame::parse` seeks the audio blocks to the bit position the `bsi` ended
/// at, so the whole frame is misread, and the frame CRC will not catch it
/// because the CRC is over the bytes and never touches the parse. Bit slack
/// does catch it.
fn account_sub(sub: &mut SubStats, index: u64, part: &oadec_eac3::Part, diag: &mut Diag) {
    let d = &part.decoded;
    let at = frame_at(index).in_substream(usize::from(part.key.1));
    sub.frames += 1;
    if sub.header.is_none() {
        sub.header = Some(d.header.clone());
    }
    if !d.crc_ok && !d.header_lost {
        sub.crc_failures += 1;
        diag.add(RuleId::SubstreamCrc, at, 1, || "CRC failure".to_string());
        if sub.first_error.is_none() {
            sub.first_error = Some(format!("group {index}: CRC failure"));
        }
    }
    if d.crc_concealed {
        return;
    }
    let slack = (d.header.frame_bytes as i64) * 8 - d.used_bits as i64;
    sub.slack_bits = Some(match sub.slack_bits {
        None => (slack, slack),
        Some((lo, hi)) => (lo.min(slack), hi.max(slack)),
    });
    if d.tail_overrun {
        sub.tail_overruns += 1;
        diag.add(RuleId::SubstreamTailOverrun, at, 1, || {
            "the audio blocks end inside the frame tail".to_string()
        });
        if sub.first_error.is_none() {
            sub.first_error = Some(format!(
                "group {index}: the audio blocks end inside the frame tail"
            ));
        }
    }
    file_breaches(&d.breaches, at, &mut sub.breaches, diag);
    if let Some(m) = d.bsi.chanmap {
        *sub.chanmaps.entry(m).or_default() += 1;
    }
    if part.lfe_implied {
        sub.lfe_implied += 1;
    }
    if sub.locations.is_empty() {
        sub.locations = part.locations.clone();
    }
}

/// Files what the syntax of a frame breaks of the constraints the standard
/// puts on an encoder ([`oadec_eac3::Breach`]), each under its rule, where
/// the frame is.
fn file_breaches(
    breaches: &[oadec_eac3::Breach],
    at: Location,
    counted: &mut BTreeMap<RuleId, u64>,
    diag: &mut Diag,
) {
    for b in breaches {
        let rule = RuleId::of_breach(b.kind);
        *counted.entry(rule).or_default() += 1;
        diag.add(rule, at, 1, || b.message());
    }
}

/// The order clause E.1.3.1.2 of TS 102 366 gives the substreams of a
/// stream, followed one syncframe at a time from the headers alone: the
/// independent substreams take the ids 0 to 7 in the order they come, each
/// followed by its dependent substreams with the ids 0 to 7 in theirs; an
/// independent substream converted from AC-3 has none (clause E.1.3.1.1);
/// and the independent substreams after 0 have its block count and sample
/// rate. What breaks it is filed as `substream.order` and
/// `substream.alignment`.
///
/// A dependent substream before the first independent one belongs to no
/// group and is `program.orphan_dependent`'s; it is not looked at here.
#[derive(Debug, Default)]
struct SubstreamOrder {
    /// The independent substream the frames are in the group of: its type
    /// and id.
    independent: Option<(oadec_eac3::StreamType, u8)>,
    /// The id the next dependent substream of the group takes.
    next_dependent: u8,
    /// Block count and sample rate of independent substream 0.
    first: Option<(u8, u32)>,
    /// Syncframes filed under `substream.order` and `substream.alignment`.
    out_of_order: u64,
    misaligned: u64,
}

impl SubstreamOrder {
    fn frame(&mut self, header: &FrameHeader, at: Location, diag: &mut Diag) {
        use oadec_eac3::StreamType;
        let id = header.substream_id;
        if header.stream_type == StreamType::Dependent {
            let Some((kind, ind)) = self.independent else {
                return;
            };
            let at = at.in_substream(usize::from(id));
            if kind == StreamType::Converted {
                self.out_of_order += 1;
                diag.add(RuleId::SubstreamOrder, at, 1, || {
                    format!("dependent substream {id} after independent substream {ind}, which was converted from AC-3 and has none")
                });
            } else if id != self.next_dependent {
                self.out_of_order += 1;
                let want = self.next_dependent;
                diag.add(RuleId::SubstreamOrder, at, 1, || {
                    format!("dependent substream {id} where dependent substream {want} comes next")
                });
            }
            self.next_dependent = id.saturating_add(1);
            return;
        }
        let before = self.independent.map(|(_, ind)| ind);
        match before {
            None if id != 0 => {
                self.out_of_order += 1;
                diag.add(RuleId::SubstreamOrder, at, 1, || {
                    format!("the stream begins with independent substream {id}, not 0")
                });
            }
            Some(b) if id != 0 && id != b.saturating_add(1) => {
                self.out_of_order += 1;
                diag.add(RuleId::SubstreamOrder, at, 1, || {
                    format!("independent substream {id} after independent substream {b}")
                });
            }
            _ => {}
        }
        let shape = (header.blocks, header.sample_rate);
        if id == 0 {
            self.first.get_or_insert(shape);
        } else if let Some(first) = self.first
            && first != shape
        {
            self.misaligned += 1;
            diag.add(RuleId::SubstreamAlignment, at, 1, || {
                format!(
                    "independent substream {id} has {} blocks at {} Hz, substream 0 {} at {} Hz",
                    shape.0, shape.1, first.0, first.1
                )
            });
        }
        self.independent = Some((header.stream_type, id));
        self.next_dependent = 0;
    }
}

/// What a Blu-ray Disc asks of a primary audio stream of the family, and
/// what of it the stream has: BDA white paper 2.5, section 3.4.1, Figure
/// 3-4. Dolby Digital to 640 kbit/s and 5.1, Dolby Digital Plus to 4.736
/// Mbit/s and 7.1, both at 48 kHz.
///
/// The rate is the stream's, every substream of every programme in it, as
/// TS 102 366 F.6.2.2 sums it: the rate of each syncframe, its bytes over the
/// time its own blocks decode to, summed from a syncframe that opens a frame
/// (an AC-3 syncframe, or independent substream 0) to the next. Where every
/// syncframe has the blocks of the one that opens the frame, that is the
/// bytes of the frame over the time the opening one decodes to. It is
/// followed on every run, which costs a sum and a comparison a syncframe,
/// and judged only when the run asks (`verify --require-disc bd`), as
/// `disc.bd_primary`.
#[derive(Debug, Default)]
struct DiscFit {
    /// The frame being summed: the rates of its syncframes so far, each in
    /// bit/s times 6 * 256 (`Self::SCALE`), so that a syncframe of 1, 2, 3
    /// or 6 blocks adds a whole number and the sum is divided once.
    open: Option<u64>,
    /// The frames summed, counted from 0.
    frames: u64,
    /// The highest rate of a frame in bit/s, and the frame it is in.
    peak: Option<(u64, u64)>,
    /// Some syncframe is of the E-AC-3 syntax: the stream is Dolby Digital
    /// Plus.
    plus: bool,
    /// The first sample rate other than 48 kHz, and the frame it is in.
    other_rate: Option<(u32, u64)>,
    /// The most channels a frame of the programme has, the LFE one in.
    channels: usize,
    /// Runs that asked for the fit and did not have it: `disc.bd_primary`.
    misses: u64,
}

impl DiscFit {
    /// The highest rate Figure 3-4 lets Dolby Digital and Dolby Digital Plus
    /// have, in bit/s, and the most channels, 5.1 and 7.1.
    const AC3: (u64, usize) = (640_000, 6);
    const EAC3: (u64, usize) = (4_736_000, 8);
    /// What the sum of [`Self::open`] is divided by: six blocks of 256
    /// samples.
    const SCALE: u64 = 6 * 256;

    fn frame(&mut self, header: &FrameHeader) {
        use oadec_eac3::StreamType;
        let opens = header.syntax == Syntax::Ac3
            || (header.stream_type != StreamType::Dependent && header.substream_id == 0);
        self.plus |= header.syntax != Syntax::Ac3;
        if opens || self.open.is_none() {
            self.close();
            if header.sample_rate != 48_000 && self.other_rate.is_none() {
                self.other_rate = Some((header.sample_rate, self.frames));
            }
            self.open = Some(0);
        }
        if let Some(sum) = &mut self.open {
            // bytes * 8 * rate / (blocks * 256), times SCALE
            let per_six = u64::from(6 / header.blocks.clamp(1, 6));
            // saturating: no stream reaches it (two thousand million
            // syncframes without one that opens a frame), and none can wrap
            *sum = sum.saturating_add(
                header.frame_bytes as u64 * 8 * u64::from(header.sample_rate) * per_six,
            );
        }
    }

    /// The frame being summed is complete.
    fn close(&mut self) {
        let Some(sum) = self.open.take() else {
            return;
        };
        let bps = sum / Self::SCALE;
        if self.peak.is_none_or(|(peak, _)| bps > peak) {
            self.peak = Some((bps, self.frames));
        }
        self.frames += 1;
    }

    /// Why the stream is no primary audio stream of a Blu-ray Disc, if it
    /// is not: nothing when it is one.
    fn misfit(&self) -> Vec<String> {
        let (name, (most_bps, most_channels)) = if self.plus {
            ("Dolby Digital Plus", Self::EAC3)
        } else {
            ("Dolby Digital", Self::AC3)
        };
        let mut why = Vec::new();
        if let Some((bps, frame)) = self.peak
            && bps > most_bps
        {
            why.push(format!(
                "{name} at {} kbit/s in frame {frame}, above the {} kbit/s of Figure 3-4",
                bps / 1000,
                most_bps / 1000
            ));
        }
        if self.channels > most_channels {
            why.push(format!(
                "{name} with {} channels, above the {} of Figure 3-4",
                self.channels, most_channels
            ));
        }
        if let Some((rate, frame)) = self.other_rate {
            why.push(format!(
                "a sample rate of {rate} Hz in frame {frame}, where Figure 3-4 has 48000 Hz"
            ));
        }
        why
    }

    /// Files a finding under `disc.bd_primary` unless the stream fits.
    fn require(&mut self, diag: &mut Diag) {
        self.close();
        let why = self.misfit();
        if why.is_empty() {
            return;
        }
        self.misses += 1;
        diag.add(RuleId::DiscBdPrimary, Location::default(), 1, || {
            format!("BD no: {}", why.join("; "))
        });
    }
}

/// A delivery a stream of the family can be held to, beyond the disc of
/// `--require-disc`: `verify --require-profile`. Each is judged only when a
/// run asks, and files one finding of its rule when the stream does not fit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Profile {
    /// Secondary audio of a Blu-ray Disc: BDA white paper, section 3.4.2,
    /// Figure 3-5 (`disc.bd_secondary`).
    BdSecondary,
    /// The access units of ATSC A/52:2018 Annex G, section 3.3
    /// (`profile.atsc`).
    Atsc,
    /// A CMAF or DASH track: ETSI TS 102 366 Annex J, with the access units
    /// and the constant parameters of Annex F (`profile.cmaf`).
    Cmaf,
}

impl Profile {
    /// Every profile, in the order a report gives them.
    pub const ALL: [Self; 3] = [Self::BdSecondary, Self::Atsc, Self::Cmaf];

    /// The name the command line takes.
    #[must_use]
    pub const fn id(self) -> &'static str {
        match self {
            Self::BdSecondary => "bd-secondary",
            Self::Atsc => "atsc",
            Self::Cmaf => "cmaf",
        }
    }

    /// The name a finding prints.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::BdSecondary => "BD secondary audio",
            Self::Atsc => "ATSC",
            Self::Cmaf => "CMAF",
        }
    }

    /// The profile the command line names `id`.
    #[must_use]
    pub fn from_id(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|p| p.id() == id)
    }

    /// The rule a stream that does not fit is filed under.
    const fn rule(self) -> RuleId {
        match self {
            Self::BdSecondary => RuleId::DiscBdSecondary,
            Self::Atsc => RuleId::ProfileAtsc,
            Self::Cmaf => RuleId::ProfileCmaf,
        }
    }
}

/// The profiles a run asks the stream to fit.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Profiles(u8);

impl Profiles {
    /// No profile.
    pub const NONE: Self = Self(0);

    /// These profiles and `profile`.
    #[must_use]
    pub const fn with(self, profile: Profile) -> Self {
        Self(self.0 | 1 << profile as u8)
    }

    /// Whether `profile` is one of these.
    #[must_use]
    pub const fn has(self, profile: Profile) -> bool {
        self.0 & 1 << profile as u8 != 0
    }

    /// Whether there is none.
    #[must_use]
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }
}

impl FromIterator<Profile> for Profiles {
    fn from_iter<I: IntoIterator<Item = Profile>>(profiles: I) -> Self {
        profiles.into_iter().fold(Self::NONE, Self::with)
    }
}

/// Reasons of one kind each, the first of every kind: a stream that breaks
/// a clause in every frame says so once.
type Reasons = Vec<(&'static str, String)>;

/// Adds the reason of `kind` that `why` says, unless one of that kind is in.
fn note(reasons: &mut Reasons, kind: &'static str, why: impl FnOnce() -> String) {
    if !reasons.iter().any(|(k, _)| *k == kind) {
        reasons.push((kind, why()));
    }
}

/// A substream of the stream, after the id of the independent substream it
/// is of: its own for an independent one, and for a dependent one that of the
/// independent substream it follows, each of which numbers its dependent
/// substreams from 0 (A/52 E.2.3.1.2).
type StreamKey = (u8, SubstreamKey);

/// What the profiles of [`Profile`] ask of a stream of the family, and what
/// of it the stream has. Followed on every run, a few comparisons a
/// syncframe and a parse of the `bsi` of a syncframe of independent
/// substream 0 with fewer than six blocks, and judged only when a run asks
/// (`verify --require-profile`).
///
/// An access unit (A/52 Annex G 3.3; TS 102 366 F.2 and J.1.4.1) is six
/// blocks of every substream, beginning with independent substream 0. With
/// fewer than six blocks a syncframe, the first opens at a syncframe with
/// `convsync` set, and the next where the one before has its six blocks:
/// A/52 asks `convsync` of the first syncframe of a PES payload, which may
/// hold several access units, and J.1.4.1 of the first of every sample, so
/// only a CMAF track needs it of each. A `convsync` set before the six
/// blocks are in begins the next access unit there: the one it cuts is a
/// fault, and the count is aligned again after a loss. Syncframes before the
/// first access unit opens are not in one, which a CMAF track, beginning with
/// its first sample, does not have; an access unit the stream ends in is not
/// judged.
#[derive(Debug, Default)]
struct ProfileFit {
    /// Syncframes seen, counted from 0.
    syncframes: u64,
    /// Syncframes before the first access unit opens.
    before_first: u64,
    /// The independent substream last seen, which the dependent substreams
    /// after it are of.
    independent: u8,
    /// The access unit open: its number from 0, and the blocks of each
    /// substream in it so far, independent substream 0 first.
    unit: Option<(u64, Vec<(StreamKey, u8)>)>,
    /// The substreams of the first access unit closed, in key order.
    first_set: Option<Vec<StreamKey>>,
    /// The header fields Annex F and J.1.5.1 keep constant, of the first
    /// syncframe of each substream: bsid, acmod, lfeon, the sample rate and
    /// frmsizecod (`u32::MAX` for none).
    params: Vec<(StreamKey, [u32; 5])>,
    /// bsmod (where a syncframe carries it) and chanmap of each substream
    /// of the programme, as first decoded: a decode is of one programme, so
    /// no dependent substream here is another's.
    coded: Vec<(SubstreamKey, Option<u8>, Option<u16>)>,
    /// The blocks of the syncframe of independent substream 0 last seen.
    blocks0: Option<u8>,
    /// Dependent substream 0 is in the stream.
    dependent0: bool,
    /// Why the access units are not those of A/52 and of Annex F and J.
    unit_why: Reasons,
    /// Why the stream is no CMAF track, of the rest of Annex F and J.
    cmaf_why: Reasons,
    /// Runs that asked for a profile and the stream did not fit it, by
    /// profile.
    misses: [u64; 3],
}

impl ProfileFit {
    /// The highest rate of Figure 3-5 for secondary audio of a Blu-ray Disc,
    /// in bit/s, and the most channels, 5.1.
    const BD_SECONDARY: (u64, usize) = (256_000, 6);
    /// The highest rate of J.3, in bit/s.
    const CMAF_BPS: u64 = 3_024_000;

    /// A syncframe, its bytes and its header.
    fn frame(&mut self, bytes: &[u8], header: &FrameHeader) {
        use oadec_eac3::StreamType;
        let n = self.syncframes;
        self.syncframes += 1;
        let key = (header.stream_type as u8, header.substream_id);
        let opens = header.syntax == Syntax::Ac3
            || (header.stream_type != StreamType::Dependent && header.substream_id == 0);
        if header.stream_type != StreamType::Dependent {
            self.independent = header.substream_id;
        }
        let key = (self.independent, key);
        self.header(n, key, opens, header);
        if opens {
            let have = self.unit.as_ref().map(|(_, parts)| parts[0].1);
            if let Some((number, parts)) = &mut self.unit
                && parts[0].1 < 6
                && convsync(bytes, header)
            {
                let (cut, have) = (*number, parts[0].1);
                note(&mut self.unit_why, "cut", || {
                    format!(
                        "access unit {cut} has {have} blocks of independent substream 0 where \
                         syncframe {n} begins the next with convsync 1, and G.3.3 and F.2 have \
                         six of every substream"
                    )
                });
                // what else the unit lacks is of the same cut
                *number += 1;
                *parts = vec![(key, header.blocks)];
                return;
            }
            if have.is_none_or(|have| have >= 6) {
                let synced = header.blocks >= 6 || convsync(bytes, header);
                let next = match self.unit.take() {
                    Some((number, parts)) => {
                        self.judge(number, &parts);
                        number + 1
                    }
                    None => 0,
                };
                if synced || have.is_some() {
                    // G.3.3 asks stream type 0 of the first syncframe of a
                    // PES payload, which opens an access unit
                    if header.stream_type == StreamType::Converted {
                        note(&mut self.unit_why, "strmtyp", || {
                            format!(
                                "access unit {next} opens at syncframe {n} of stream type 2, \
                                 where G.3.3 has stream type 0"
                            )
                        });
                    }
                    // A/52 asks convsync of the first syncframe of a PES
                    // payload, which may hold several access units and which
                    // a stream does not show; J.1.4.1 asks it of every
                    // sample
                    if !synced {
                        note(&mut self.cmaf_why, "convsync", || {
                            format!(
                                "access unit {next} opens at syncframe {n} with convsync 0, \
                                 where J.1.4.1 has it 1"
                            )
                        });
                    }
                    self.unit = Some((next, vec![(key, header.blocks)]));
                } else {
                    self.before_first += 1;
                }
                return;
            }
        }
        match &mut self.unit {
            Some((_, parts)) => match parts.iter_mut().find(|(k, _)| *k == key) {
                Some((_, blocks)) => *blocks = blocks.saturating_add(header.blocks),
                None => parts.push((key, header.blocks)),
            },
            None => self.before_first += 1,
        }
    }

    /// What Annex J asks of the header of syncframe `n`, of substream `key`.
    fn header(&mut self, n: u64, of: StreamKey, opens: bool, header: &FrameHeader) {
        use oadec_eac3::StreamType;
        let (_, key) = of;
        let why = &mut self.cmaf_why;
        if header.stream_type == StreamType::Converted {
            note(why, "strmtyp", || {
                format!("syncframe {n} is of stream type 2, which J.1.5.2.1 does not allow")
            });
        } else if header.substream_id != 0 {
            note(why, "substreams", || {
                format!(
                    "{} in syncframe {n}, where J.1.5.2.1 has independent substream 0 \
                     and at most dependent substream 0",
                    substream(key)
                )
            });
        } else if header.stream_type == StreamType::Dependent {
            self.dependent0 = true;
        }
        if header.acmod == 0 {
            note(why, "acmod", || {
                format!("acmod 0 in syncframe {n}, which J.1.5.1 does not allow")
            });
        }
        if opens {
            self.blocks0 = Some(header.blocks);
        } else if let Some(blocks0) = self.blocks0
            && blocks0 != header.blocks
        {
            note(why, "numblkscod", || {
                format!(
                    "{} blocks of {} in syncframe {n} and {blocks0} of independent \
                     substream 0, where J.1.5.2.1 has one numblkscod",
                    header.blocks,
                    substream(key)
                )
            });
        }
        let now = [
            u32::from(header.bsid),
            u32::from(header.acmod),
            u32::from(header.lfeon),
            header.sample_rate,
            header.frmsizecod.map_or(u32::MAX, u32::from),
        ];
        match self.params.iter().find(|(k, _)| *k == of) {
            None => self.params.push((of, now)),
            Some((_, was)) => {
                const NAMES: [&str; 5] =
                    ["bsid", "acmod", "lfeon", "the sample rate", "frmsizecod"];
                if let Some(i) = (0..5).find(|&i| was[i] != now[i]) {
                    let was = was[i];
                    note(why, "constant", || {
                        format!(
                            "{} of {} goes from {was} to {} in syncframe {n}, where F.1 and \
                             J.1.5.1 keep it",
                            NAMES[i],
                            substream(key),
                            now[i]
                        )
                    });
                }
            }
        }
    }

    /// The access unit `number`, closed: the blocks of each substream in it.
    fn judge(&mut self, number: u64, parts: &[(StreamKey, u8)]) {
        for &(key, blocks) in parts {
            if blocks != 6 {
                note(&mut self.unit_why, "blocks", || {
                    format!(
                        "access unit {number} has {blocks} blocks of {}, where G.3.3 and F.2 \
                         have six of every substream",
                        substream_of(key)
                    )
                });
            }
        }
        let mut set: Vec<StreamKey> = parts.iter().map(|(key, _)| *key).collect();
        set.sort_unstable();
        match &self.first_set {
            None => self.first_set = Some(set),
            Some(first) if *first != set => note(&mut self.cmaf_why, "set", || {
                format!(
                    "access unit {number} has {} substreams and the first one {}, where F.1 \
                     keeps their number",
                    set.len(),
                    first.len()
                )
            }),
            Some(_) => {}
        }
    }

    /// bsmod and chanmap of the substreams of a decoded programme frame,
    /// which J.1.5.1 keeps constant.
    fn coded(&mut self, frame: &ProgramFrame) {
        for part in &frame.parts {
            let d = &part.decoded;
            if d.concealed {
                continue;
            }
            let bsmod =
                (d.header.syntax == Syntax::Ac3 || d.bsi.info_metadata).then_some(d.bsi.bsmod);
            self.carried(part.key, frame.index, bsmod, d.bsi.chanmap);
        }
    }

    /// bsmod and chanmap of substream `key` in programme frame `index`,
    /// where the frame carries them.
    fn carried(&mut self, key: SubstreamKey, index: u64, bsmod: Option<u8>, chanmap: Option<u16>) {
        let Some((_, was_bsmod, was_chanmap)) = self.coded.iter_mut().find(|(k, ..)| *k == key)
        else {
            self.coded.push((key, bsmod, chanmap));
            return;
        };
        for (name, was, now) in [
            ("bsmod", was_bsmod.map(u16::from), bsmod.map(u16::from)),
            ("chanmap", *was_chanmap, chanmap),
        ] {
            if let (Some(was), Some(now)) = (was, now)
                && was != now
            {
                note(&mut self.cmaf_why, "coded", || {
                    format!(
                        "{name} of {} goes from {was} to {now} in frame {index}, where J.1.5.1 \
                         keeps it",
                        substream(key)
                    )
                });
            }
        }
        // a field no frame carried yet is taken from the first that does
        if was_bsmod.is_none() {
            *was_bsmod = bsmod;
        }
        if was_chanmap.is_none() {
            *was_chanmap = chanmap;
        }
    }

    /// Why the stream does not fit `profile`, if it does not: nothing when
    /// it does.
    fn misfit(&self, profile: Profile, disc: &DiscFit) -> Vec<String> {
        let mut why = Vec::new();
        let units = |why: &mut Vec<String>| {
            if self.first_set.is_none() && self.unit.is_none() && self.syncframes > 0 {
                why.push(
                    "no access unit opens: no syncframe of independent substream 0 has six \
                     blocks or convsync 1"
                        .to_string(),
                );
            }
            why.extend(self.unit_why.iter().map(|(_, w)| w.clone()));
        };
        let rate = |why: &mut Vec<String>, most_bps: u64, clause: &str| {
            if let Some((bps, frame)) = disc.peak
                && bps > most_bps
            {
                why.push(format!(
                    "{} kbit/s in frame {frame}, above the {} kbit/s of {clause}",
                    bps / 1000,
                    most_bps / 1000
                ));
            }
            if let Some((rate, frame)) = disc.other_rate {
                why.push(format!(
                    "a sample rate of {rate} Hz in frame {frame}, where {clause} has 48000 Hz"
                ));
            }
        };
        match profile {
            Profile::BdSecondary => {
                let (most_bps, most_channels) = Self::BD_SECONDARY;
                if !disc.plus {
                    why.push("Dolby Digital, where Figure 3-5 has Dolby Digital Plus".to_string());
                }
                rate(&mut why, most_bps, "Figure 3-5");
                if disc.channels > most_channels {
                    why.push(format!(
                        "{} channels, above the {most_channels} of Figure 3-5",
                        disc.channels
                    ));
                }
            }
            Profile::Atsc => units(&mut why),
            Profile::Cmaf => {
                units(&mut why);
                // a track begins with its first sample: a stream that does
                // not is cut from one, or no track
                if self.before_first > 0 && (self.unit.is_some() || self.first_set.is_some()) {
                    let before = self.before_first;
                    why.push(format!(
                        "{before} syncframe{} before the first sample opens, where J.1.4.1 has \
                         the track begin with independent substream 0 and convsync 1",
                        if before == 1 { "" } else { "s" }
                    ));
                }
                why.extend(self.cmaf_why.iter().map(|(_, w)| w.clone()));
                if disc.plus {
                    let bsid = |key: SubstreamKey| {
                        self.params
                            .iter()
                            .find(|((_, k), _)| *k == key)
                            .map(|(_, params)| params[0])
                    };
                    let independent = (oadec_eac3::StreamType::Independent as u8, 0);
                    let dependent = (oadec_eac3::StreamType::Dependent as u8, 0);
                    if let Some(bsid) = bsid(independent) {
                        let (allowed, alone): (&[u32], _) = if self.dependent0 {
                            (&[6, 8, 16], "with dependent substream 0")
                        } else {
                            (&[16], "alone")
                        };
                        if !allowed.contains(&bsid) {
                            why.push(format!(
                                "bsid {bsid} of independent substream 0 {alone}, where \
                                 J.1.5.2.2 has {}",
                                allowed
                                    .iter()
                                    .map(ToString::to_string)
                                    .collect::<Vec<_>>()
                                    .join(", ")
                            ));
                        }
                    }
                    if let Some(bsid) = bsid(dependent)
                        && bsid != 16
                    {
                        why.push(format!(
                            "bsid {bsid} of dependent substream 0, where J.1.5.2.3 has 16"
                        ));
                    }
                }
                rate(&mut why, Self::CMAF_BPS, "J.3");
            }
        }
        why
    }

    /// Files a finding under the rule of each profile of `asked` that the
    /// stream does not fit.
    fn require(&mut self, asked: Profiles, disc: &mut DiscFit, diag: &mut Diag) {
        disc.close();
        for profile in Profile::ALL {
            if !asked.has(profile) {
                continue;
            }
            let why = self.misfit(profile, disc);
            if why.is_empty() {
                continue;
            }
            self.misses[profile as usize] += 1;
            diag.add(profile.rule(), Location::default(), 1, || {
                format!("{} no: {}", profile.name(), why.join("; "))
            });
        }
    }
}

/// Whether a syncframe has `convsync` set, which one of six blocks does not
/// carry.
fn convsync(bytes: &[u8], header: &FrameHeader) -> bool {
    header.blocks < 6
        && oadec_eac3::Bsi::parse(bytes, header).is_ok_and(|bsi| bsi.convsync == Some(true))
}

/// A substream by its key, as a reason names it.
fn substream((stream_type, id): SubstreamKey) -> String {
    let kind = match stream_type {
        0 => "independent",
        1 => "dependent",
        _ => "converted",
    };
    format!("{kind} substream {id}")
}

/// [`substream`], and of a dependent substream of another programme than that
/// of independent substream 0, which one it is of.
fn substream_of((independent, key): StreamKey) -> String {
    if independent != 0 && key.0 == oadec_eac3::StreamType::Dependent as u8 {
        format!("{} of independent substream {independent}", substream(key))
    } else {
        substream(key)
    }
}

/// The sampling frequency of a programme, as its sound frames say it. A change
/// of it ends one stream and begins another: what is made of the frames before
/// it and of those after it has no sample in common.
#[derive(Debug, Default, Clone, Copy)]
pub(crate) struct Rate(Option<u32>);

impl Rate {
    /// The frequency that ends where `input` begins, if that is a frame of
    /// the independent substream `decoder` decodes that says another one. A
    /// frame that is not sound changes nothing: its header may be what is
    /// damaged. But where `decoder` decodes the first one all the same, the
    /// output begins with it, and at its frequency.
    pub(crate) fn left_at(
        &mut self,
        decoder: &ProgramDecoder,
        input: &oadec_eac3::FrameInput<'_>,
    ) -> Option<u32> {
        let header = input.header();
        let says = header.stream_type != oadec_eac3::StreamType::Dependent
            && header.substream_id == decoder.config().programme.unwrap_or(0)
            && self.0 != Some(header.sample_rate)
            && !input.is_lost();
        if !says {
            return None;
        }
        if crate::erasure::is_sound(input.bytes(), header) {
            return self.0.replace(header.sample_rate);
        }
        if self.0.is_none() && !decoder.conceals_crc(input) {
            self.0 = Some(header.sample_rate);
        }
        None
    }
}

/// A frame group of a pass, as it is handed on.
#[derive(Debug)]
pub(crate) struct Group<'a> {
    frame: &'a ProgramFrame,
    /// The sampling frequency before this group and the one that begins with
    /// it, which a damaged frame may not say.
    rate_change: Option<(u32, u32)>,
    ended: Cell<bool>,
}

impl Group<'_> {
    /// Says that the output ends before this group, so that nothing is
    /// missing from it here or later.
    pub(crate) fn end_output(&self) {
        self.ended.set(true);
    }
}

impl std::ops::Deref for Group<'_> {
    type Target = ProgramFrame;

    fn deref(&self) -> &ProgramFrame {
        self.frame
    }
}

/// What a pass counts of the sampling frequencies of the programme.
#[derive(Debug, Default)]
struct Rates {
    /// Times it changed under a decode that does not follow it.
    changes: u64,
    /// The frequency left, until the first group after it is accounted for.
    left: Option<u32>,
    /// How long the samples before the last change last, in seconds, how many
    /// they are, and the frequency of those after it.
    before: (f64, u64),
    now: Option<u32>,
}

/// Where a decode ended because the sampling frequency changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct RateStop {
    /// The frame group that has another frequency, and the byte it begins at.
    pub(crate) group: u64,
    pub(crate) offset: u64,
    pub(crate) from: u32,
    pub(crate) to: u32,
}

impl RateStop {
    /// Where `group` begins another sampling frequency.
    pub(crate) fn at(group: &Group<'_>) -> Option<Self> {
        group.rate_change.map(|(from, to)| Self {
            group: group.index,
            offset: group.offset,
            from,
            to,
        })
    }

    /// Says that the output ends there, `samples` samples long.
    pub(crate) fn print(self, samples: u64, err: &mut dyn Write) -> io::Result<()> {
        writeln!(
            err,
            "stopped at frame group {} (byte {}): the sampling frequency changed from {} Hz to \
             {} Hz; {samples} samples written",
            self.group, self.offset, self.from, self.to
        )
    }
}

/// Adds what assembling the programme found after its sampling frequency
/// changed to what it found before.
fn add_stats(all: &mut oadec_eac3::ProgramStats, more: &oadec_eac3::ProgramStats) {
    all.groups += more.groups;
    all.other_program_frames += more.other_program_frames;
    all.orphan_dependents += more.orphan_dependents;
    all.layout_changes += more.layout_changes;
    all.layout_follows += more.layout_follows;
    all.misaligned += more.misaligned;
    all.over_capacity += more.over_capacity;
    all.location_errors += more.location_errors;
    all.lfe_implied += more.lfe_implied;
    all.dependent_dropped += more.dependent_dropped;
    all.duplicate_substream_frames += more.duplicate_substream_frames;
    all.stalled_substreams += more.stalled_substreams;
    all.missing_substream_frames += more.missing_substream_frames;
    all.max_pending_groups = all.max_pending_groups.max(more.max_pending_groups);
    for (key, n) in &more.decode_errors {
        *all.decode_errors.entry(*key).or_default() += n;
    }
    for (key, n) in &more.undecoded_crc_failures {
        *all.undecoded_crc_failures.entry(*key).or_default() += n;
    }
    all.silence_left_out += more.silence_left_out;
    if all.first_error.is_none() {
        all.first_error.clone_from(&more.first_error);
    }
    if all.first_error_beside_changes.is_none() {
        all.first_error_beside_changes
            .clone_from(&more.first_error_beside_changes);
    }
}

/// Decodes the programme carried by independent substream 0 and the dependent
/// substreams that follow it, and collects statistics; `on_pcm` receives the
/// merged frame groups in order. It is given up with an error at the first
/// syncframe at which `go_on` says no.
fn pass_while(
    source: &Source,
    opts: Options,
    config: ProgramConfig,
    on_crc_error: oadec_eac3::OnCrcError,
    go_on: &dyn Fn() -> bool,
    on_pcm: impl FnMut(&Group<'_>) -> Result<()>,
) -> Result<(Pass, u64, u64)> {
    pass_listing(
        source,
        opts,
        config,
        on_crc_error,
        &|_| go_on(),
        Diag::DEFAULT_MAX_PER_RULE,
        on_pcm,
    )
}

/// [`pass_while`], keeping at most `listed` findings of a rule in full (0
/// keeps every one). The limit changes what is listed and never a count.
/// `go_on` is asked at every syncframe with what the pass has found so far.
fn pass_listing(
    source: &Source,
    opts: Options,
    config: ProgramConfig,
    on_crc_error: oadec_eac3::OnCrcError,
    go_on: &dyn Fn(&Pass) -> bool,
    listed: usize,
    on_pcm: impl FnMut(&Group<'_>) -> Result<()>,
) -> Result<(Pass, u64, u64)> {
    let walk = Walk::new(opts, config, on_crc_error, listed);
    walk_over(source, walk, go_on, on_pcm)
}

/// [`pass_listing`] by a `walk` that has taken nothing yet.
fn walk_over(
    source: &Source,
    mut walk: Walk,
    go_on: &dyn Fn(&Pass) -> bool,
    mut on_pcm: impl FnMut(&Group<'_>) -> Result<()>,
) -> Result<(Pass, u64, u64)> {
    let (_, sync_errors, skipped) = for_each_cut(source, walk.on_crc_error, |cut| match cut {
        Cut::Frame(input) => {
            if !go_on(&walk.p) {
                bail!("the pass was given up");
            }
            walk.frame_input(input.offset(), &input, &mut on_pcm)
        }
        Cut::Gap {
            offset,
            sync_error,
            bytes,
        } => {
            walk.gap(offset, sync_error, bytes);
            Ok(())
        }
    })?;
    walk.end(sync_errors, skipped, &mut on_pcm)
}

/// A pass over an AC-3 family stream, told one syncframe and one gap at a
/// time: what [`pass_listing`] does with what the bytes of a file are, and
/// what a stream decoded as it arrives does with what its splitter tells.
#[derive(Debug)]
pub(crate) struct Walk {
    dec: ProgramDecoder,
    opts: Options,
    on_crc_error: oadec_eac3::OnCrcError,
    rate: Rate,
    /// The groups before the sampling frequency last changed, which the
    /// decoder that took over from there does not count.
    groups_before: u64,
    /// The number of the next group.
    next_group: u64,
    /// The first syncframe withheld for its checksum.
    first_withheld: Option<u64>,
    p: Pass,
    /// Puts silence where groups are missing, for a decode asked to.
    filler: Option<Filler>,
    diag: Diag,
    seen: ProgramSeen,
    /// Where the independent frame begins that waits in the programme
    /// decoder for the frame after it ([`ProgramConfig::decorrelation`]),
    /// so that what taking it counts is filed where it is.
    held_at: Option<u64>,
}

impl Walk {
    /// The programme its decoder was made with.
    pub(crate) fn config(&self) -> ProgramConfig {
        self.dec.config()
    }

    pub(crate) fn new(
        opts: Options,
        config: ProgramConfig,
        on_crc_error: oadec_eac3::OnCrcError,
        listed: usize,
    ) -> Self {
        let decorrelating = (config.decorrelation != oadec_eac3::Decorrelation::Off)
            .then(|| config.programme.unwrap_or(0));
        Self {
            dec: ProgramDecoder::with_config(opts, config).with_crc_policy(on_crc_error),
            opts,
            on_crc_error,
            rate: Rate::default(),
            groups_before: 0,
            next_group: 0,
            first_withheld: None,
            p: Pass {
                decorrelating,
                follows: config.layout == oadec_eac3::LayoutPolicy::Follow,
                ..Pass::default()
            },
            filler: None,
            diag: Diag::new(listed),
            seen: ProgramSeen::default(),
            held_at: None,
        }
    }

    /// This walk, for a decode that delivers the core alone if `on`: the
    /// channels that change are the core's. The dependent substreams come and
    /// go as they do for a decode that follows the programme, which waits for
    /// none that has left.
    pub(crate) fn core_only(mut self, on: bool) -> Self {
        if on {
            self.p.core = (!self.p.follows).then(Vec::new);
            let config = ProgramConfig {
                layout: oadec_eac3::LayoutPolicy::Follow,
                ..self.dec.config()
            };
            let silence = self.dec.silence_allowance();
            self.dec =
                ProgramDecoder::with_config(self.opts, config).with_crc_policy(self.on_crc_error);
            self.dec = self.dec.with_silence_allowance(silence);
        }
        self
    }

    /// This walk, for a decode that writes what it hands on, the core alone
    /// if `core_only`: the silence for damaged frames has a limit.
    pub(crate) fn limiting_silence(mut self, core_only: bool) -> Self {
        let allowance = oadec_eac3::SilenceAllowance::new(core_only);
        self.dec = self.dec.with_silence_allowance(Some(allowance));
        self
    }

    /// This walk, for a decode that fills what is missing if `on`.
    pub(crate) fn fill_missing(mut self, on: bool) -> Self {
        self.filler = on.then(Filler::default);
        self.dec = self.dec.keeping_seams(on);
        self
    }

    /// What bounds the silence a decode that fills puts in.
    pub(crate) fn budget(&mut self) -> Option<&mut fill::Budget> {
        self.filler.as_mut().map(|filler| &mut filler.budget)
    }

    /// Whether the concealment policy withholds this syncframe's body.
    pub(crate) fn conceals_crc(&self, input: &oadec_eac3::FrameInput<'_>) -> bool {
        self.dec.conceals_crc(input)
    }

    /// The findings so far.
    pub(crate) fn diag(&self) -> &Diag {
        &self.diag
    }

    /// With the decorrelation on, the independent frame that waits for the
    /// one after it ([`ProgramConfig::decorrelation`]), taken as `next`, that
    /// frame's bytes and header, says (`None`: the stream has ended): the frame groups it completes go to
    /// `on_pcm`, and what it counts is filed where the frame is, as it is
    /// with the decorrelation off. Where it is, if a frame waited.
    ///
    /// [`Self::frame`] and [`Self::end`] call it; a caller that tells what
    /// is filed frame by frame calls it before them, to tell what the
    /// waiting frame let go where that frame is.
    pub(crate) fn settle(
        &mut self,
        next: Option<&oadec_eac3::FrameInput<'_>>,
        mut on_pcm: &mut dyn FnMut(&Group<'_>) -> Result<()>,
    ) -> Result<Option<u64>> {
        let Some(held_at) = self.held_at else {
            return Ok(None);
        };
        self.dec.settle_input(next)?;
        if self.dec.is_waiting() {
            return Ok(None);
        }
        self.held_at = None;
        self.groups(&mut on_pcm)?;
        self.seen
            .file(self.dec.stats(), Location::byte(held_at), &mut self.diag);
        Ok(Some(held_at))
    }

    /// Hands on the frame groups that are complete, numbered from the first
    /// of the stream.
    fn groups(&mut self, on_pcm: &mut impl FnMut(&Group<'_>) -> Result<()>) -> Result<()> {
        while let Some(mut frame) = self.dec.pop() {
            frame.index += self.groups_before;
            self.next_group = frame.index + 1;
            if let Some(filler) = &mut self.filler {
                for (frame, fill) in filler.take(frame) {
                    self.group(&frame, fill, on_pcm)?;
                }
            } else {
                self.group(&frame, None, on_pcm)?;
            }
        }
        Ok(())
    }

    /// Hands on a frame group, with the silence `fill` says is before it.
    fn group(
        &mut self,
        frame: &ProgramFrame,
        fill: Option<Fill>,
        on_pcm: &mut impl FnMut(&Group<'_>) -> Result<()>,
    ) -> Result<()> {
        let sample = self.p.samples + frame.leading_silence;
        account(&mut self.p, frame, on_pcm, &mut self.diag)?;
        let asked = self.filler.is_some().then_some(fill);
        self.p.note_missing(frame, sample, asked);
        Ok(())
    }

    /// The sampling frequency changes from `left` at `offset`: the stream of
    /// that frequency ends there, and what follows is decoded as a stream
    /// that begins there. Neither the overlap nor what a tool looks ahead
    /// reaches from the one into the other.
    fn change_rate(
        &mut self,
        left: u32,
        offset: u64,
        on_pcm: &mut dyn FnMut(&Group<'_>) -> Result<()>,
    ) -> Result<()> {
        self.settle(None, on_pcm)?;
        self.close(Location::byte(offset), on_pcm)?;
        self.dec = ProgramDecoder::with_config(self.opts, self.dec.config())
            .with_crc_policy(self.on_crc_error)
            .with_silence_allowance(self.dec.silence_allowance())
            .keeping_seams(self.filler.is_some());
        self.seen = ProgramSeen::default();
        self.groups_before = self.next_group;
        // the substreams of the access unit are held to its first
        if self.dec.config().programme.unwrap_or(0) == 0 {
            self.p.order.first = None;
        }
        if let Some(core) = &mut self.p.core {
            core.clear();
        }
        self.p.joc_counter = JocCounter::default();
        let rates = &mut self.p.rates;
        let (seconds, samples) = rates.before;
        rates.before = (
            seconds + (self.p.samples - samples) as f64 / f64::from(left),
            self.p.samples,
        );
        rates.now = self.rate.0;
        rates.left = Some(left);
        Ok(())
    }

    /// Ends the decoder: the groups it still holds go to `on_pcm`, and what
    /// it counted is added to the pass, filed at `at`.
    fn close(
        &mut self,
        at: Location,
        mut on_pcm: &mut dyn FnMut(&Group<'_>) -> Result<()>,
    ) -> Result<()> {
        if let Err(error) = self.dec.finish() {
            if let Eac3Error::ProgrammeNotFound { wanted, .. } = &error
                && self.p.input_crc_failures > 0
            {
                let error =
                    crate::calls::no_stream(format!("could not identify programme {wanted}"));
                return Err(unidentified_crc(error, self.p.input_crc_failures));
            }
            return Err(programme_missing(error));
        }
        self.groups(&mut on_pcm)?;
        if let Some((frame, fill)) = self.filler.as_mut().and_then(Filler::finish) {
            self.group(&frame, fill, &mut on_pcm)?;
        }
        let (dec, p) = (&self.dec, &mut self.p);
        let (count, first) = dec.crc_concealment();
        p.crc_concealed += count;
        self.first_withheld = self.first_withheld.or(first);
        p.headers_lost += dec.headers_lost();
        self.seen.file(dec.stats(), at, &mut self.diag);
        add_stats(&mut p.program, dec.stats());
        for &(status, n) in dec.decorrelation() {
            match p.decorrelated.iter_mut().find(|(s, _)| *s == status) {
                Some((_, all)) => *all += n,
                None => p.decorrelated.push((status, n)),
            }
        }
        // what a programme that keeps its channels began with, and what one
        // that follows them came to
        if p.layout.is_none() || p.follows {
            p.layout = dec.layout().cloned().or(p.layout.take());
        }
        Ok(())
    }

    /// A syncframe at `offset`; the frame groups it completes go to
    /// `on_pcm`.
    pub(crate) fn frame(
        &mut self,
        offset: u64,
        bytes: &[u8],
        header: &FrameHeader,
        on_pcm: &mut dyn FnMut(&Group<'_>) -> Result<()>,
    ) -> Result<()> {
        self.frame_input(
            offset,
            &oadec_eac3::FrameInput::new(bytes, header).at(offset),
            on_pcm,
        )
    }

    pub(crate) fn header_for<'a>(
        &'a self,
        input: &'a oadec_eac3::FrameInput<'_>,
    ) -> Option<&'a FrameHeader> {
        self.dec.header_for(input)
    }

    pub(crate) fn frame_input(
        &mut self,
        offset: u64,
        input: &oadec_eac3::FrameInput<'_>,
        mut on_pcm: &mut dyn FnMut(&Group<'_>) -> Result<()>,
    ) -> Result<()> {
        if let Some(left) = self.rate.left_at(&self.dec, input) {
            self.change_rate(left, offset, on_pcm)?;
        }
        // the independent frame before this one, if it waited for this one
        self.settle(Some(input), on_pcm)?;
        let damaged = self.dec.conceals_crc(input);
        if input.is_lost() {
            self.lost(offset, input.bytes().len() as u64);
        } else if damaged {
            self.p.input_crc_failures += 1;
        }
        if let Some(h) = self.dec.header_for(input) {
            let mut header = h.clone();
            header.frame_bytes = input.header().frame_bytes;
            self.p
                .order
                .frame(&header, Location::byte(offset), &mut self.diag);
            self.p.disc.frame(&header);
            // A short frame's conversion sync bit is in its untrusted BSI.
            let bytes = if damaged { &[] } else { input.bytes() };
            self.p.profile.frame(bytes, &header);
            let key = (header.stream_type as u8, header.substream_id);
            *self.p.substreams.entry(key).or_default() += 1;
            match header.stream_type {
                oadec_eac3::StreamType::Dependent => self.p.dependent += 1,
                _ => self.p.independent += 1,
            }
        }
        self.dec.push_input(input)?;
        self.groups(&mut on_pcm)?;
        // what assembling the programme counted while it took this frame
        self.seen
            .file(self.dec.stats(), Location::byte(offset), &mut self.diag);
        if self.dec.is_waiting() && self.held_at.is_none() {
            self.held_at = Some(offset);
        }
        Ok(())
    }

    /// The `bytes` of a syncframe at `offset` whose header does not read.
    #[cold]
    fn lost(&mut self, offset: u64, bytes: u64) {
        let at = Location::byte(offset);
        self.diag.add(RuleId::FrameSync, at, 1, || {
            "the header of the syncframe here does not read".to_string()
        });
        self.diag.add(RuleId::FrameSkipped, at, bytes, || {
            format!("{bytes} bytes of a syncframe whose header does not read, which is silence in its place")
        });
    }

    /// Bytes at `offset` that are no syncframe.
    pub(crate) fn gap(&mut self, offset: u64, sync_error: bool, bytes: u64) {
        let diag = &mut self.diag;
        if sync_error {
            diag.add(RuleId::FrameSync, Location::byte(offset), 1, || {
                "no syncframe starts here".to_string()
            });
        }
        if bytes > 0 {
            match self.p.skipped_at.back_mut() {
                Some((at, before)) if !self.dec.buffered_group_after(*at) => *before += bytes,
                _ => self.p.skipped_at.push_back((offset, bytes)),
            }
            diag.add(RuleId::FrameSkipped, Location::byte(offset), bytes, || {
                let s = if bytes == 1 { "" } else { "s" };
                format!("{bytes} byte{s} that belong to no syncframe")
            });
        }
    }

    /// The stream has ended, with `sync_errors` and `skipped` bytes: the
    /// frame groups still held go to `on_pcm`, and the pass is drawn up.
    pub(crate) fn end(
        mut self,
        sync_errors: u64,
        skipped: u64,
        on_pcm: &mut dyn FnMut(&Group<'_>) -> Result<()>,
    ) -> Result<(Pass, u64, u64)> {
        self.run_out(on_pcm)?;
        Ok(self.draw_up(sync_errors, skipped))
    }

    /// The first half of [`Self::end`]: the frame groups still held.
    pub(crate) fn run_out(
        &mut self,
        on_pcm: &mut dyn FnMut(&Group<'_>) -> Result<()>,
    ) -> Result<()> {
        // the end of the stream lets the last waiting frame go
        self.settle(None, on_pcm)?;
        self.close(Location::default(), on_pcm)
    }

    /// The second half of [`Self::end`]: the pass.
    pub(crate) fn draw_up(self, sync_errors: u64, skipped: u64) -> (Pass, u64, u64) {
        let Self {
            mut p,
            mut diag,
            first_withheld,
            ..
        } = self;
        // where frames are concealed for their checksums, these are of the
        // groups left out, and are counted below
        let undecoded: u64 = p.program.undecoded_crc_failures.values().sum();
        let undelivered = p
            .crc_concealed
            .saturating_sub(p.crc_concealed_delivered + undecoded);
        if undelivered > 0 {
            p.crc_failures += undelivered;
            diag.add(
                RuleId::FrameCrc,
                Location::byte(first_withheld.unwrap_or_default()),
                undelivered,
                || "CRC failure in a syncframe that supplied no audio".to_string(),
            );
        }
        // decode errors of the independent substream are the ones that stop a
        // decode; a dependent substream's are reported against that substream
        p.decode_errors = p
            .program
            .decode_errors
            .iter()
            .filter(|((t, _), _)| *t != 1)
            .map(|(_, n)| *n)
            .sum();
        for ((t, id), n) in &p.program.decode_errors {
            if *t == 1 {
                p.subs.entry((*t, *id)).or_default().decode_errors = *n;
            }
        }
        for (key, n) in &p.program.undecoded_crc_failures {
            if key.0 == 1 {
                p.subs.entry(*key).or_default().crc_failures += n;
            } else {
                p.crc_failures += n;
            }
        }
        if p.first_error.is_none() {
            p.first_error = p.program.first_error.clone();
        }
        if p.first_fault.is_none() {
            p.first_fault = p.program.first_error.clone();
        }
        if p.emdf.missing_containers() > 0
            && p.emdf.first_error.is_none()
            && let Some(frame) = p.emdf.first_missing
        {
            p.emdf.first_error = Some(format!(
                "frame {frame}: no EMDF container in the skip fields"
            ));
        }
        p.emdf.file_missing(&mut diag);
        p.diag = diag;
        // a rule and its counter are one fact told twice
        debug_assert_eq!(disagreement(&p, sync_errors, skipped), None);
        (p, sync_errors, skipped)
    }
}

/// Refuses a stream that carries other programmes and not the one that is
/// decoded where none is named, programme 0, as a programme that is named and
/// not carried is refused ([`programme_missing`]).
pub(crate) fn programme_carried(p: &Pass, named: Option<u8>) -> Result<()> {
    let dependent = oadec_eac3::StreamType::Dependent as u8;
    let mut seen: Vec<u8> = p
        .substreams
        .keys()
        .filter(|(kind, _)| *kind != dependent)
        .map(|(_, id)| *id)
        .collect();
    if named.is_some() || seen.is_empty() || seen.contains(&0) {
        return Ok(());
    }
    seen.sort_unstable();
    seen.dedup();
    let error = programme_missing(Eac3Error::ProgrammeNotFound { wanted: 0, seen });
    Err(if p.input_crc_failures > 0 {
        unidentified_crc(error, p.input_crc_failures)
    } else {
        error
    })
}

impl Pass {
    /// Notes what is missing before `frame`, whose first sample is `sample`
    /// of the output. `asked` is what a decode that fills made of the place.
    fn note_missing(&mut self, frame: &ProgramFrame, sample: u64, asked: Option<Option<Fill>>) {
        let payloads = std::mem::take(&mut self.emdf.joc_seq_group);
        let mut skipped = 0;
        while let Some(&(at, bytes)) = self.skipped_at.front()
            && at < frame.offset
        {
            self.skipped_at.pop_front();
            skipped += bytes;
        }
        if self.ended {
            return;
        }
        let change = self.emdf.joc_change.take();
        if change.is_some_and(JocChange::counts_anew) {
            self.joc_counter = JocCounter::default();
        }
        let counted = self.joc_counter.counts();
        let lack = self.joc_counter.frame(frame, payloads);
        let lack = if !counted && skipped > 0 && self.frames > 1 {
            // where nothing counts the frames, the bytes are all there is
            Some((None, MissingBasis::SkippedBytes))
        } else {
            lack.map(|samples| (samples, MissingBasis::JocSequence))
        };
        if let Some((samples, basis)) = lack {
            let missing = Missing {
                byte_offset: frame.offset,
                sample: Some(sample),
                samples,
                filled: false,
                unfilled: None,
                basis,
            };
            self.missing.push(fill::settled(missing, asked));
        }
    }

    /// The syncframes of the programme, those concealed among them.
    fn syncframes(&self) -> u64 {
        self.independent + self.dependent + self.crc_concealed + self.headers_lost
    }

    /// How long the samples of the programme last, in seconds: each at the
    /// sampling frequency it was coded at, which for a stream that keeps one
    /// is that of its first frame, `header`.
    fn duration(&self, header: &FrameHeader) -> f64 {
        let (seconds, samples) = self.rates.before;
        let rate = self.rates.now.unwrap_or(header.sample_rate);
        seconds + (self.samples - samples) as f64 / f64::from(rate)
    }

    /// The findings of the pass by rule.
    pub(crate) fn diag(&self) -> &Diag {
        &self.diag
    }
}

/// What assembling the programme had counted the last time it was looked
/// at, so that what it counts while it takes one frame is filed where that
/// frame is.
#[derive(Debug, Default)]
struct ProgramSeen {
    counts: [u64; 9],
    decode_errors: BTreeMap<(u8, u8), u64>,
    undecoded_crc_failures: BTreeMap<(u8, u8), u64>,
    silence_left_out: u64,
}

impl ProgramSeen {
    /// The rules the counters of a programme are, in the order of `counts`,
    /// and what a finding of each says.
    const RULES: [(RuleId, &'static str); 9] = [
        (
            RuleId::ProgramDependentDropped,
            "the channels of a dependent frame did not reach the programme",
        ),
        (
            RuleId::ProgramOrphanDependent,
            "a dependent frame with no independent substream before it",
        ),
        (
            RuleId::ProgramMisaligned,
            "a dependent frame of another block count or sample rate than its independent substream",
        ),
        (
            RuleId::ProgramLocation,
            "the channel map of a dependent frame cannot be read",
        ),
        (
            RuleId::ProgramOverCapacity,
            "a channel past the sixteen of a programme was dropped",
        ),
        (
            RuleId::ProgramLayoutChange,
            "the channels of the group are not the channels the programme began with",
        ),
        (
            RuleId::ProgramDuplicateFrame,
            "a second frame of a substream in one group",
        ),
        (
            RuleId::ProgramStalledSubstream,
            "a substream stopped supplying frames and was flushed",
        ),
        (
            RuleId::ProgramMissingFrame,
            "a group was delivered without the frame of one of its substreams",
        ),
    ];

    fn counts(stats: &oadec_eac3::ProgramStats) -> [u64; 9] {
        [
            stats.dependent_dropped,
            stats.orphan_dependents,
            stats.misaligned,
            stats.location_errors,
            stats.over_capacity,
            stats.layout_changes,
            stats.duplicate_substream_frames,
            stats.stalled_substreams,
            stats.missing_substream_frames,
        ]
    }

    /// Files what `stats` has counted since the last call, at `at`.
    fn file(&mut self, stats: &oadec_eac3::ProgramStats, at: Location, diag: &mut Diag) {
        let now = Self::counts(stats);
        for (((rule, says), before), after) in Self::RULES.iter().zip(&mut self.counts).zip(now) {
            for _ in *before..after {
                diag.add(*rule, at, 1, || (*says).to_string());
            }
            *before = after;
        }
        for (key, &after) in &stats.decode_errors {
            let before = self.decode_errors.entry(*key).or_default();
            // a dependent substream's are told apart from the ones that stop
            // a decode
            let (rule, place) = if key.0 == 1 {
                (RuleId::SubstreamDecode, at.in_substream(usize::from(key.1)))
            } else {
                (RuleId::FrameDecode, at)
            };
            for _ in *before..after {
                diag.add(rule, place, 1, || "the frame would not decode".to_string());
            }
            *before = after;
        }
        for (key, &after) in &stats.undecoded_crc_failures {
            let before = self.undecoded_crc_failures.entry(*key).or_default();
            let place = at.in_substream(usize::from(key.1));
            let (rule, place) = if key.0 == 1 {
                (RuleId::SubstreamCrc, place)
            } else {
                (RuleId::FrameCrc, at)
            };
            for _ in *before..after {
                diag.add(rule, place, 1, || "CRC failure".to_string());
            }
            *before = after;
        }
        let before = std::mem::replace(&mut self.silence_left_out, stats.silence_left_out);
        let samples = stats.silence_left_out - before;
        if samples > 0 {
            diag.add(RuleId::ProgramSilenceLeftOut, at, samples, || {
                format!("{samples} {SILENCE_LEFT_OUT}")
            });
        }
    }
}

/// Each rule of the catalog with the counter it is counted under, as the
/// pass counted it.
fn counters(p: &Pass, sync_errors: u64, skipped: u64) -> [(RuleId, u64); 65] {
    let e = &p.emdf;
    let subs = |of: fn(&SubStats) -> u64| p.subs.values().map(of).sum::<u64>();
    // a breach of the independent substream and of the dependent ones
    let broke = |rule: RuleId| {
        let count = |m: &BTreeMap<RuleId, u64>| m.get(&rule).copied().unwrap_or(0);
        count(&p.breaches) + p.subs.values().map(|s| count(&s.breaches)).sum::<u64>()
    };
    [
        (RuleId::FrameSync, sync_errors),
        (RuleId::FrameSkipped, skipped),
        (RuleId::FrameDecode, p.decode_errors),
        (RuleId::FrameCrc, p.crc_failures),
        (RuleId::FrameTailOverrun, p.tail_overruns),
        (RuleId::SubstreamDecode, subs(|s| s.decode_errors)),
        (RuleId::SubstreamCrc, subs(|s| s.crc_failures)),
        (RuleId::SubstreamTailOverrun, subs(|s| s.tail_overruns)),
        (RuleId::ProgramDependentDropped, p.program.dependent_dropped),
        (RuleId::ProgramOrphanDependent, p.program.orphan_dependents),
        (RuleId::ProgramMisaligned, p.program.misaligned),
        (RuleId::ProgramLocation, p.program.location_errors),
        (RuleId::ProgramOverCapacity, p.program.over_capacity),
        (RuleId::ProgramLayoutChange, p.program.layout_changes),
        (RuleId::ProgramRateChange, p.rates.changes),
        (
            RuleId::ProgramDuplicateFrame,
            p.program.duplicate_substream_frames,
        ),
        (
            RuleId::ProgramStalledSubstream,
            p.program.stalled_substreams,
        ),
        (
            RuleId::ProgramMissingFrame,
            p.program.missing_substream_frames,
        ),
        (RuleId::ProgramSilenceLeftOut, p.program.silence_left_out),
        (RuleId::EmdfMissingContainer, e.missing_containers()),
        (RuleId::EmdfPayloadConfig, e.payload_config_violations),
        (RuleId::BsiComplexityIndex, p.complexity_mismatches),
        (RuleId::OamdParse, e.oamd_errors),
        (RuleId::OamdUnusable, e.oamd_unusable),
        (RuleId::OamdStaleSize, e.oamd_stale_sizes),
        (RuleId::OamdVersion, e.oamd_other_versions),
        (RuleId::OamdReservedValue, e.oamd_reserved_values),
        (RuleId::OamdUnknownElement, e.oamd_unknown_elements),
        (RuleId::OamdUnreadElement, e.oamd_unread_elements),
        (RuleId::OamdPadding, e.oamd_padding),
        (RuleId::JocParse, e.joc_errors),
        (RuleId::JocReservedExtConfig, e.joc_reserved_ext),
        (RuleId::JocSizeMismatch, e.joc_size_mismatch),
        (RuleId::EmdfSyntaxVersion, e.protection.other_versions()),
        (
            RuleId::EmdfProtectionReserved,
            e.protection.reserved_primary_code,
        ),
        (RuleId::EmdfProtectionChanged, e.protection.changes),
        (RuleId::EmdfDurationGroups, e.duration_groups_over),
        (RuleId::EmdfReservedBit, e.reserved_bits),
        (RuleId::EmdfContainerPadding, e.fill_nonzero),
        (RuleId::EmdfPayloadUnknown, e.payloads_unknown),
        (RuleId::EmdfPayloadUnparsed, e.payloads_unparsed),
        (RuleId::EmdfProtectionTruncated, e.protection_truncated),
        (RuleId::JocSequenceRestart, e.joc_seq_restarts),
        (RuleId::JocSequenceGap, e.joc_seq_gaps),
        (RuleId::JocMissingPayload, e.joc_missing),
        (RuleId::JocProgramChange, e.joc_changes),
        (RuleId::JocUndeclared, e.joc_undeclared),
        (RuleId::EmdfBrokenContainer, e.broken_containers),
        (
            RuleId::AudblkExponentReuse,
            broke(RuleId::AudblkExponentReuse),
        ),
        (
            RuleId::AudblkParameterReuse,
            broke(RuleId::AudblkParameterReuse),
        ),
        (
            RuleId::AudblkReuseAfterChange,
            broke(RuleId::AudblkReuseAfterChange),
        ),
        (
            RuleId::AudblkCouplingChannels,
            broke(RuleId::AudblkCouplingChannels),
        ),
        (RuleId::AudblkSpxRegion, broke(RuleId::AudblkSpxRegion)),
        (
            RuleId::AudblkDeltaReserved,
            broke(RuleId::AudblkDeltaReserved),
        ),
        (RuleId::AudblkDeltaRange, broke(RuleId::AudblkDeltaRange)),
        (
            RuleId::BsiDialnormReserved,
            broke(RuleId::BsiDialnormReserved),
        ),
        (RuleId::AudfrmUnusedFlag, broke(RuleId::AudfrmUnusedFlag)),
        (RuleId::FrameFiveEighths, broke(RuleId::FrameFiveEighths)),
        (RuleId::SubstreamOrder, p.order.out_of_order),
        (RuleId::SubstreamAlignment, p.order.misaligned),
        (RuleId::EmdfPayloadFrequency, e.payload_repeats),
        (RuleId::DiscBdPrimary, p.disc.misses),
        (
            RuleId::DiscBdSecondary,
            p.profile.misses[Profile::BdSecondary as usize],
        ),
        (
            RuleId::ProfileAtsc,
            p.profile.misses[Profile::Atsc as usize],
        ),
        (
            RuleId::ProfileCmaf,
            p.profile.misses[Profile::Cmaf as usize],
        ),
    ]
}

/// What is not the same in the findings and in the counters of a pass, if
/// anything: a rule that fired another number of times than its counter
/// counted, or a verdict the two do not share.
fn disagreement(p: &Pass, sync_errors: u64, skipped: u64) -> Option<String> {
    for (rule, counter) in counters(p, sync_errors, skipped) {
        let filed = p.diag.get(rule).map_or(0, |t| t.magnitude);
        if filed != counter {
            return Some(format!(
                "{}: findings of {filed} and a counter of {counter}",
                rule.info().id
            ));
        }
    }
    (p.diag.passes(Severity::Error) != is_clean(p, sync_errors, skipped))
        .then(|| "the findings and the counters give two verdicts".to_string())
}

/// Folds one decoded frame into the pass statistics.
fn account(
    p: &mut Pass,
    frame: &ProgramFrame,
    on_pcm: &mut impl FnMut(&Group<'_>) -> Result<()>,
    diag: &mut Diag,
) -> Result<()> {
    let index = frame.index;
    let d = frame.core();
    let group = Group {
        frame,
        rate_change: p.rates.left.take().zip(p.rates.now),
        ended: Cell::new(false),
    };
    if let Some(stop) = RateStop::at(&group).filter(|_| !p.follows) {
        p.rates.changes += 1;
        let problem = format!(
            "the sampling frequency changed from {} Hz to {} Hz",
            stop.from, stop.to
        );
        for first in [&mut p.first_fault, &mut p.first_error] {
            first.get_or_insert_with(|| format!("frame {index}: {problem}"));
        }
        let at = Location::byte(frame.offset);
        diag.add(RuleId::ProgramRateChange, at, 1, || problem);
    }
    if let Some(core) = &mut p.core {
        let channels = &frame.parts[0].locations;
        if core.is_empty() {
            core.clone_from(channels);
            p.layout.get_or_insert_with(|| frame.layout.clone());
        }
        if core != channels {
            p.program.layout_changes += 1;
            let names = |of: &[ChannelLoc]| of.iter().map(|c| c.name()).collect::<Vec<_>>();
            let problem = format!(
                "group {index}: the core changed from {:?} to {:?}",
                names(core),
                names(channels)
            );
            for first in [&mut p.first_fault, &mut p.first_error] {
                first.get_or_insert_with(|| problem.clone());
            }
            let at = Location::byte(frame.offset);
            diag.add(RuleId::ProgramLayoutChange, at, 1, || {
                "the channels of the core are not the channels it began with".to_string()
            });
        }
    }
    p.frames += 1;
    p.samples += frame.leading_silence;
    p.crc_concealed_delivered += frame
        .parts
        .iter()
        .filter(|part| part.decoded.crc_concealed && !part.decoded.header_lost)
        .count() as u64;
    p.disc.channels = p.disc.channels.max(frame.layout.channels.len());
    p.profile.coded(frame);
    for part in frame.parts.iter().skip(1) {
        account_sub(p.subs.entry(part.key).or_default(), index, part, diag);
    }
    if d.concealed {
        // Silence in the place of a frame that would not decode, which the
        // programme decoder counted and `ProgramSeen` files. It has its place
        // and its samples and says nothing: no level, no downmix, no coding
        // tool, no container. Whether its checksum holds it does say, and
        // that is what tells a frame that is damaged from one written so.
        if !d.crc_concealed {
            p.syntax_concealed += 1;
            p.first_syntax_concealed.get_or_insert(index);
        }
        p.concealed += 1;
        if !d.crc_ok && !d.header_lost {
            crc_failure(p, index, diag);
        }
        // the objects of a dependent substream that is whole go on beside it
        if !frame.metadata_part().decoded.concealed {
            scan_metadata(p, frame, index, diag);
        }
        p.heard += u64::from(d.pcm.first().is_some_and(|channel| !channel.is_empty()));
        p.samples += d.header.samples() as u64;
        on_pcm(&group)?;
        p.ended |= group.ended.get();
        return Ok(());
    }
    if p.first.is_none() {
        p.first = Some((d.header.clone(), d.bsi.clone()));
    }
    file_breaches(&d.breaches, frame_at(index), &mut p.breaches, diag);
    *p.dialnorm.entry(d.bsi.dialnorm).or_default() += 1;
    if let Some(said) = d.bsi.downmix {
        *p.downmix.entry(said).or_default() += 1;
    }
    merge(&mut p.coverage, &d.coverage);
    if d.coverage.aht {
        p.aht_frames += 1;
    }
    if d.coverage.spectral_extension {
        p.spx_frames += 1;
    }
    if d.coverage.enhanced_coupling {
        p.ecpl_frames += 1;
    }
    if d.coverage.delta_allocation {
        p.dba_frames += 1;
    }
    if d.coverage.transient_pre_noise {
        p.tpnp_frames += 1;
        for (ch, t) in d.transproc.iter().enumerate() {
            if let Some(t) = t {
                p.transients.push((index, ch, t.loc, t.len));
            }
        }
    }
    if d.tail_overrun {
        p.tail_overruns += 1;
        diag.add(RuleId::FrameTailOverrun, frame_at(index), 1, || {
            "the audio blocks end inside the frame tail".to_string()
        });
        if p.first_error.is_none() {
            p.first_error = Some(format!(
                "frame {index}: the audio blocks end inside the frame tail"
            ));
        }
    }
    if !d.crc_ok {
        crc_failure(p, index, diag);
    }
    scan_metadata(p, frame, index, diag);
    if frame.parts.len() > 1 {
        p.emdf.containers_in_independent += count_containers(&d.skip_fields);
    }
    for part in &frame.parts {
        if !part.decoded.auxdata.is_empty() {
            p.emdf.auxdata_frames += 1;
            p.emdf.auxdata_bytes += part.decoded.auxdata.len() as u64;
            p.emdf.containers_in_auxdata +=
                count_containers(std::slice::from_ref(&part.decoded.auxdata));
        }
        if part.decoded.auxdata_overrun {
            p.emdf.auxdata_overruns += 1;
        }
    }
    let heard = d.pcm.first().is_some_and(|channel| !channel.is_empty());
    p.heard += u64::from(heard);
    if let Some(g) = p.emdf.last_clipgain {
        if (g - 1.0).abs() > 1e-9 {
            p.clipgains.push((index, g));
        }
        if heard {
            let peak = d
                .pcm
                .iter()
                .flat_map(|c| c.iter())
                .fold(0.0f32, |a, &v| a.max(v.abs()));
            let e = p
                .core_peak
                .entry((g * 1000.0).round() as u32)
                .or_insert((0.0, 0.0, 0));
            e.0 = e.0.max(f64::from(peak));
            e.1 += f64::from(peak);
            e.2 += 1;
        }
    }
    p.samples += d.header.samples() as u64;
    on_pcm(&group)?;
    p.ended |= group.ended.get();
    Ok(())
}

/// Follows the metadata and the JOC payload of a frame group.
fn scan_metadata(p: &mut Pass, frame: &ProgramFrame, index: u64, diag: &mut Diag) {
    // TS 103 420 clause 8.2: with dependent substreams present the EMDF
    // container carrying OAMD and JOC is in the last dependent substream. With
    // none, `metadata_part` is the independent substream and this is exactly
    // what it was before.
    // TS 103 420 clause 8.3.1: the addbsi extension is in the same substream
    // as the container. It is read before the scan, because a frame that
    // carries no skip field at all is a lost container exactly where the
    // substream declares one.
    let carrier = &frame.metadata_part().decoded;
    let extension = carrier.bsi.joc_extension();
    if !carrier.crc_concealed && !frame.unresolved_crc {
        p.emdf
            .scan_frame(index, &carrier.skip_fields, JocSeen::of(frame), diag);
        if p.metadata_bsi.is_none() {
            p.metadata_bsi = Some(carrier.bsi.clone());
        }
    }
    // of this frame: one without the metadata has nothing to be held to
    let total = p.emdf.oamd_total.take();
    if let Some((true, complexity)) = extension
        && let Some(total) = total
        && let Some(problem) = complexity_problem(complexity, total)
    {
        p.complexity_mismatches += 1;
        diag.add(RuleId::BsiComplexityIndex, frame_at(index), 1, || {
            problem.clone()
        });
        if p.first_error.is_none() {
            p.first_error = Some(format!("frame {index}: {problem}"));
        }
    }
}

/// Counts and files a frame of the independent substream whose checksum
/// fails, decoded or not.
fn crc_failure(p: &mut Pass, index: u64, diag: &mut Diag) {
    p.crc_failures += 1;
    diag.add(RuleId::FrameCrc, frame_at(index), 1, || {
        "CRC failure".to_string()
    });
    let problem = format!("frame {index}: CRC failure");
    if p.first_fault.is_none() {
        p.first_fault = Some(problem.clone());
    }
    if p.first_error.is_none() {
        p.first_error = Some(problem);
    }
}

/// Whether the report of a pass has rows for the clip gains: where the JOC
/// payloads of the stream carry more than one. What the payloads say of them
/// is of the stream; the level of the core under each is of the samples, and
/// a report has it when its pass made them (`verify --decode`).
fn reports_clip_gains(emdf: &EmdfStats) -> bool {
    emdf.joc_clipgain.len() > 1
}

/// How many EMDF containers a substream's skip fields hold, for the evidence
/// counter above. Nothing is parsed beyond the container itself.
fn count_containers(skip: &[Vec<u8>]) -> u64 {
    container::candidates(&container::joined(skip))
        .filter(|(_, candidate)| candidate.is_ok())
        .count() as u64
}

/// The largest absolute dequantized matrix coefficient of one JOC payload.
fn joc_peak(j: &Joc) -> f64 {
    let mut peak = 0.0f64;
    for o in j.objects.iter().flatten() {
        for dp in &o.mtx_q {
            for ch in dp.iter().take(j.num_channels) {
                for &q in ch.iter().take(o.num_bands) {
                    peak = peak.max(oadec_joc::dequantize(q, o.quant_idx).abs());
                }
            }
        }
    }
    peak
}

/// TS 103 420 clause 8.3.2.2: `complexity_index_type_a` equals the total of
/// bed, ISF and dynamic objects the OAMD programme assignment declares, and is
/// at most 16. What is wrong with an index, if anything.
fn complexity_problem(complexity: u8, oamd_total: usize) -> Option<String> {
    if usize::from(complexity) != oamd_total {
        Some(format!(
            "complexity_index_type_a {complexity} differs from the OAMD object total {oamd_total} (clause 8.3)"
        ))
    } else if complexity > 16 {
        Some(format!(
            "complexity_index_type_a {complexity} exceeds 16 (clause 8.3)"
        ))
    } else {
        None
    }
}

/// Whether a pass found nothing wrong: every frame decoded, every CRC and
/// every metadata payload checked out, in a stream that carries EMDF every frame
/// with skip fields held a container that opens, no byte of the file was
/// skipped, and the payload configuration and the complexity index are what
/// TS 103 420 requires.
fn is_clean(p: &Pass, sync_errors: u64, skipped: u64) -> bool {
    p.decode_errors == 0
        && p.crc_failures == 0
        && p.tail_overruns == 0
        && sync_errors == 0
        && skipped == 0
        && p.emdf.oamd_errors == 0
        && p.emdf.oamd_unusable == 0
        && p.emdf.joc_errors == 0
        && p.emdf.joc_reserved_ext == 0
        && p.emdf.joc_size_mismatch == 0
        && p.emdf.joc_missing == 0
        && p.emdf.joc_changes == 0
        && p.emdf.joc_undeclared == 0
        && p.emdf.broken_containers == 0
        && p.emdf.missing_containers() == 0
        && p.emdf.protection_truncated == 0
        && p.emdf.payload_config_violations == 0
        && p.complexity_mismatches == 0
        // a disc the run asked for and the stream does not fit
        && p.disc.misses == 0
        // a profile the run asked for and the stream does not fit
        && p.profile.misses.iter().all(|&misses| misses == 0)
        // A dependent substream that was seen and whose channels did not reach
        // the output means the programme was truncated, whatever the frames
        // that did decode looked like. A second programme is legal and is not
        // counted here.
        && p.program.is_clean()
        && p.rates.changes == 0
        && p.subs
            .values()
            .all(|s| s.decode_errors == 0 && s.crc_failures == 0 && s.tail_overruns == 0)
}

/// One line per substream of the selected programme, in bitstream order:
/// what it codes, what its channels are, and whether they reached the output.
fn program_parts(p: &Pass, h: &FrameHeader) -> Vec<Value> {
    let mut parts = vec![json!({
        "substream": "independent 0",
        "syntax": syntax_name(h),
        "acmod": h.acmod,
        "lfeon": h.lfeon,
        "chanmap": Value::Null,
        "channels": Decoder::channel_names(h),
        "frames": p.frames,
        "merged": true,
        "bit_rate": h.bit_rate(),
        "crc_failures": p.crc_failures,
        "decode_errors": p.decode_errors,
        "tail_overruns": p.tail_overruns,
    })];
    for ((t, id), sub) in &p.subs {
        let sh = sub.header.as_ref();
        parts.push(json!({
            "substream": format!("{} {id}", if *t == 1 { "dependent" } else { "independent" }),
            "syntax": sh.map(syntax_name),
            "acmod": sh.map(|h| h.acmod),
            "lfeon": sh.map(|h| h.lfeon),
            "chanmap": sub.chanmaps.keys().map(|m| format!("0x{m:04x}")).collect::<Vec<_>>(),
            "channels": sub.locations.iter().map(|c| c.name()).collect::<Vec<_>>(),
            "frames": sub.frames,
            "merged": true,
            "bit_rate": sh.map(oadec_eac3::FrameHeader::bit_rate),
            "crc_failures": sub.crc_failures,
            "decode_errors": sub.decode_errors,
            "tail_overruns": sub.tail_overruns,
            "lfe_implied": sub.lfe_implied,
            "unread_bits": sub.slack_bits.map(|(lo, hi)| json!([lo, hi])),
            "first_error": sub.first_error,
        }));
    }
    parts
}

/// The faults `is_clean` weighs, in the form a delivery path reports, less the
/// findings that make a file non-conformant without making what was delivered
/// untrustworthy (`docs/exit-codes.md`): frames that end inside their own tail,
/// which are out of spec and decode to the audio FFmpeg, Dolby and oadec agree
/// on; payload configurations outside table 56 of TS 103 420; and a complexity
/// index that disagrees with the OAMD. A delivery prints them and keeps its
/// verdict; `verify` still calls the file non-conformant.
fn findings(p: &Pass, sync_errors: u64, skipped: u64) -> Findings {
    let mut f = Findings::default();
    f.note(p.decode_errors, "frames failed to decode");
    f.note(p.crc_failures, "CRC failures");
    f.note(sync_errors, "sync errors");
    f.note(skipped, "bytes skipped");
    f.note(
        p.emdf.oamd_errors,
        "Object Audio Metadata payloads failed to parse",
    );
    f.note(
        p.emdf.oamd_unusable,
        "Object Audio Metadata payloads the programme cannot take",
    );
    f.note(p.emdf.joc_errors, "JOC payloads failed to parse");
    f.note(
        p.emdf.joc_reserved_ext,
        "JOC payloads with a reserved joc_ext_config_idx",
    );
    f.note(
        p.emdf.joc_size_mismatch,
        "JOC payloads whose declared size was wrong",
    );
    f.note(p.emdf.joc_missing, JOC_MISSING);
    f.note(p.emdf.broken_containers, BROKEN_CONTAINERS);
    f.note(
        p.emdf.missing_containers(),
        "frames whose skip fields held no EMDF container that opens",
    );
    f.note(
        p.emdf.protection_truncated,
        "EMDF containers whose length ends inside their protection block",
    );
    f.note(
        p.program.dependent_dropped,
        "dependent substream frames dropped",
    );
    f.note(
        p.program.orphan_dependents,
        "dependent frames with no independent substream",
    );
    f.note(
        p.program.misaligned,
        "misaligned dependent substream frames",
    );
    f.note(p.program.location_errors, "unreadable channel maps");
    f.note(
        p.program.over_capacity,
        "channels past the sixteen a programme may carry",
    );
    f.note(
        p.program.layout_changes,
        "mid-stream channel layout changes",
    );
    f.note(p.rates.changes, "mid-stream sampling frequency changes");
    f.note(
        p.program.duplicate_substream_frames,
        "substream frames repeated within one group",
    );
    f.note(
        p.program.stalled_substreams,
        "substreams flushed after they stopped supplying frames",
    );
    f.note(
        p.program.missing_substream_frames,
        "substream frames that never came out of their decoder",
    );
    for (key, sub) in &p.subs {
        let id = key.1;
        f.note(
            sub.decode_errors,
            &format!("frames of dependent substream {id} failed to decode"),
        );
        f.note(
            sub.crc_failures,
            &format!("CRC failures in dependent substream {id}"),
        );
    }
    f.note(
        p.crc_concealed,
        "E-AC-3 syncframes concealed after CRC failure",
    );
    f.note(p.headers_lost, HEADERS_LOST);
    f.note(p.program.silence_left_out, SILENCE_LEFT_OUT);
    f.first_problem(p.first_fault.as_deref());
    f.note(p.missing.filled(), "gaps filled with silence");
    p.missing.tell(&mut f);
    f
}

/// The report of a pass as `--json` prints it, or `None` when no frame of the
/// stream decoded: there is nothing to report of it then but that.
fn pass_json(
    name: &str,
    p: &Pass,
    sync_errors: u64,
    skipped: u64,
    elapsed: f64,
    fail_on: Severity,
) -> Option<Value> {
    let (h, bsi) = p.first.as_ref()?;
    let names = p.layout.as_ref().map_or_else(
        || Decoder::channel_names(h),
        oadec_eac3::ProgramLayout::names,
    );
    let duration = p.duration(h);
    // TS 103 420 clause 8.3.1: the extension is in the substream that carries
    // the container, which is not the independent one when a dependent follows
    let meta = p.metadata_bsi.as_ref().unwrap_or(bsi);
    let joc = meta.joc_extension();
    let e = &p.emdf;
    let payload_ids: serde_json::Map<String, Value> = e
        .payload_ids
        .iter()
        .map(|(k, v)| (k.to_string(), Value::from(*v)))
        .collect();
    let report = json!({
        "file": name,
        "syntax": syntax_name(h),
        "sample_rate": h.sample_rate,
        "channels": names,
        "blocks_per_frame": h.blocks,
        "bit_rate": h.bit_rate(),
        "bsid": h.bsid,
        "frames": p.frames,
        "independent_frames": p.independent,
        "dependent_frames": p.dependent,
        "samples": p.samples,
        "duration": duration,
        "clean": verdict(p, sync_errors, skipped, fail_on),
        "failures": {
            "sync_errors": sync_errors,
            "skipped_bytes": skipped,
            "decode_errors": p.decode_errors,
            "crc_failures": p.crc_failures,
            "tail_overruns": p.tail_overruns,
            "oamd_errors": e.oamd_errors,
            "oamd_unusable": e.oamd_unusable,
            "missing_containers": e.missing_containers(),
            "oamd_stale_sizes": e.oamd_stale_sizes,
            "joc_errors": e.joc_errors,
            "joc_reserved_ext_config": e.joc_reserved_ext,
            "joc_size_mismatches": e.joc_size_mismatch,
            "payload_config_violations": e.payload_config_violations,
            "complexity_mismatches": p.complexity_mismatches,
            "dependent_dropped": p.program.dependent_dropped,
            "orphan_dependents": p.program.orphan_dependents,
            "substream_decode_errors": p.subs.values().map(|s| s.decode_errors).sum::<u64>(),
            "substream_crc_failures": p.subs.values().map(|s| s.crc_failures).sum::<u64>(),
            "substream_tail_overruns": p.subs.values().map(|s| s.tail_overruns).sum::<u64>(),
            "location_errors": p.program.location_errors,
            "misaligned_substreams": p.program.misaligned,
            "channels_over_capacity": p.program.over_capacity,
            "layout_changes": p.program.layout_changes,
            "duplicate_substream_frames": p.program.duplicate_substream_frames,
            "stalled_substreams": p.program.stalled_substreams,
            "missing_substream_frames": p.program.missing_substream_frames,
        },
        "diagnostics": diagnostics_json(&p.diag, frame_seconds(h), fail_on),
        "program": program_parts(p, h),
        "other_program_frames": p.program.other_program_frames,
        "max_pending_groups": p.program.max_pending_groups,
        "coverage": coverage_list(&p.coverage),
        "aht_frames": p.aht_frames,
        "spx_frames": p.spx_frames,
        "ecpl_frames": p.ecpl_frames,
        "tpnp_frames": p.tpnp_frames,
        "dba_frames": p.dba_frames,
        "clipgains": p
            .clipgains
            .iter()
            .map(|&(frame, gain)| serde_json::json!({ "frame": frame, "gain": gain }))
            .collect::<Vec<_>>(),
        "transients": p
            .transients
            .iter()
            .map(|&(frame, channel, loc, len)| {
                serde_json::json!({
                    "frame": frame,
                    "channel": channel,
                    "loc": loc,
                    "len": len,
                })
            })
            .collect::<Vec<_>>(),
        "joc_extension": joc.map(|(flag, complexity)| json!({
            "flag": flag,
            "complexity_index": complexity,
        })),
        "dialnorm": p.dialnorm.keys().collect::<Vec<_>>(),
        "downmix": downmix_json(&p.downmix),
        "emdf": {
            "frames_with_skip": e.frames_with_skip,
            "skip_bytes": e.skip_bytes,
            "containers": e.containers,
            "container_errors": e.container_errors,
            "containers_in_independent_substream": e.containers_in_independent,
            "auxdata_frames": e.auxdata_frames,
            "auxdata_bytes": e.auxdata_bytes,
            "containers_in_auxdata": e.containers_in_auxdata,
            "auxdata_overruns": e.auxdata_overruns,
            "false_syncs": e.false_syncs,
            "payload_ids": payload_ids,
            "oamd_ok": e.oamd_ok,
            "oamd_errors": e.oamd_errors,
            "oamd_object_gains_db": e.oamd_gain_size.gains_db.iter()
                .map(|(db, n)| (db.to_string(), *n))
                .collect::<BTreeMap<_, _>>(),
            "oamd_muted_updates": e.oamd_gain_size.muted,
            "oamd_sized_updates": e.oamd_gain_size.sized,
            "joc_payloads": e.joc,
            "protection": e.protection,
        },
        "joc": (e.joc > 0).then(|| json!({
            "parsed": e.joc_ok,
            "errors": e.joc_errors,
            "reserved_ext_config": e.joc_reserved_ext,
            "size_mismatches": e.joc_size_mismatch,
            "non_zero_padding": e.joc_padding_nonzero,
            "downmix_configs": e.joc_dmx.keys().collect::<Vec<_>>(),
            "objects_per_payload": e.joc_objects.keys().collect::<Vec<_>>(),
            "bands": e.joc_bands.keys().collect::<Vec<_>>(),
            "sparse_objects": e.joc_sparse,
            "sparse_and_steep_objects": e.joc_sparse_steep,
            "dense_objects": e.joc_dense,
            "absent_objects": e.joc_absent_objects,
            "steep_objects": e.joc_steep,
            "fine_quantized_objects": e.joc_fine,
            "coarse_quantized_objects": e.joc_coarse,
            "two_data_points": e.joc_two_dpoints,
            "interpolation_branches": e.joc_interp.iter()
                .map(|(k, v)| ((*k).to_string(), Value::from(*v)))
                .collect::<serde_json::Map<String, Value>>(),
            "rare_branch_frames": e.joc_rare_frames.iter()
                .map(|(k, v)| ((*k).to_string(), Value::from(v.clone())))
                .collect::<serde_json::Map<String, Value>>(),
            "offset_ts": e.joc_offset_ts.iter()
                .map(|(k, v)| (k.to_string(), Value::from(*v)))
                .collect::<serde_json::Map<String, Value>>(),
            "seq_count_zero": e.joc_seq_zero,
            "seq_count_first": e.joc_seq_first,
            "seq_count_restarts": e.joc_seq_restarts,
            "seq_count_gaps": e.joc_seq_gaps,
            // clause 6.3.3.2, x1000 so the ladder stays exact in JSON
            "clipgain_x1000": e.joc_clipgain.keys().collect::<Vec<_>>(),
            "clipgain_frames": e
                .joc_clipgain
                .iter()
                .filter(|(g, _)| **g != 1000)
                .map(|(_, n)| n)
                .sum::<u64>(),
        })),
        "first_error": p.first_error.as_ref().or(e.first_error.as_ref()),
        "missing": p.missing.to_json(),
        "missing_count": p.missing.count(),
        "seconds": elapsed,
    });
    let mut report = report;
    if let Some(said) = decorrelation_json(p) {
        report["decorrelation"] = said;
    }
    if p.crc_concealed > 0 {
        report["crc_concealed_syncframes"] = json!(p.crc_concealed);
    }
    Some(report)
}

/// What a report says the experimental decorrelation did, where it was on:
/// the programme, and for each outcome whether it was applied, the reason
/// where it was not, and the substream frames it was the outcome of, in the
/// order each was first met.
fn decorrelation_json(p: &Pass) -> Option<Value> {
    let programme = p.decorrelating?;
    let frames: Vec<Value> = p
        .decorrelated
        .iter()
        .map(|(status, n)| match status {
            oadec_eac3::DecorrelationStatus::Applied => {
                json!({ "applied": true, "reason": null, "frames": n })
            }
            oadec_eac3::DecorrelationStatus::NotApplied(why) => {
                json!({ "applied": false, "reason": why.reason(), "frames": n })
            }
        })
        .collect();
    Some(json!({
        "mode": "experimental",
        "programme": programme,
        "frames": frames,
    }))
}

/// What the summary says the decorrelation did, frame by frame: the
/// frames of each outcome, in the order each was first met.
fn decorrelation_said(done: &[(oadec_eac3::DecorrelationStatus, u64)]) -> String {
    if done.is_empty() {
        return "no frame decoded".to_string();
    }
    done.iter()
        .map(|(status, n)| {
            let s = if *n == 1 { "" } else { "s" };
            format!("{n} substream frame{s}, {status}")
        })
        .collect::<Vec<_>>()
        .join("; ")
}

/// What is said of the syncframes concealed because their own header does
/// not read.
pub(crate) const HEADERS_LOST: &str = "E-AC-3 syncframes concealed whose header does not read";

/// What is said of the samples [`oadec_eac3::SilenceAllowance`] had no room
/// for.
pub(crate) const SILENCE_LEFT_OUT: &str =
    "samples of silence left out, more than the damaged E-AC-3 syncframes have room for";

/// Reports failed checksums when programme discovery cannot deliver audio.
pub(crate) fn unidentified_crc(error: anyhow::Error, count: u64) -> anyhow::Error {
    error.context(format!("{count} E-AC-3 syncframes failed CRC in the input"))
}

/// What is said of a stream that has frames none of which decodes: there is
/// nothing to report of it but that.
pub(crate) fn no_frames(name: &str) -> String {
    format!("{name}: no decodable frames")
}

/// Delivery findings for the policy that withholds damaged bodies from the
/// decoder. Inspection can read those bodies and report additional faults.
pub(crate) fn report_concealment(
    f: &Findings,
    written: bool,
    lossy: bool,
    err: &mut dyn Write,
) -> io::Result<crate::integrity::Verdict> {
    crate::missing::print(f.missing(), f.missing_count(), err)?;
    if lossy {
        writeln!(
            err,
            "the output was written and does not carry the whole programme; see the lines above"
        )?;
    }
    writeln!(err, "integrity: {}", f.entries().join(", "))?;
    if let Some(first) = f.first() {
        writeln!(err, "first problem: {first}")?;
    }
    if written {
        writeln!(
            err,
            "the output contains concealed syncframes; `oadec verify` inspects the original frame bodies"
        )?;
    } else {
        writeln!(
            err,
            "no audio was written; `--on-crc-error decode` decodes the frames as they are"
        )?;
    }
    Ok(f.verdict())
}

/// Writes the report of a pass to `out`, as JSON or as text. Of a pass that
/// read no frame it says so to `err`, and writes nothing to `out`.
#[allow(
    clippy::too_many_arguments,
    reason = "what a pass found, how it is to be shown and the two places it goes"
)]
fn print_pass(
    name: &str,
    p: &Pass,
    dropped_delay: u64,
    sync_errors: u64,
    skipped: u64,
    elapsed: f64,
    fail_on: Severity,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> io::Result<()> {
    let Some((h, bsi)) = &p.first else {
        if p.crc_concealed + p.headers_lost > 0 {
            writeln!(
                err,
                "{name}: {} E-AC-3 syncframes concealed after CRC failure; {} samples written",
                p.crc_concealed + p.headers_lost,
                p.samples - dropped_delay
            )?;
        } else {
            writeln!(err, "{}", no_frames(name))?;
        }
        return Ok(());
    };
    let names = p.layout.as_ref().map_or_else(
        || Decoder::channel_names(h),
        oadec_eac3::ProgramLayout::names,
    );
    let duration = p.duration(h);
    // TS 103 420 clause 8.3.1: the extension is in the substream that carries
    // the container, which is not the independent one when a dependent follows
    let meta = p.metadata_bsi.as_ref().unwrap_or(bsi);
    let joc = meta.joc_extension();
    writeln!(out, "File:              {name}")?;
    writeln!(
        out,
        "Stream:            {} bsid {}, {} Hz, {} blocks/frame, {} kbit/s",
        syntax_name(h),
        h.bsid,
        h.sample_rate,
        h.blocks,
        h.bit_rate() / 1000
    )?;
    if p.subs.is_empty() {
        writeln!(
            out,
            "Channels:          {} (acmod {}{}): {}",
            names.len(),
            h.acmod,
            if h.lfeon { " + LFE" } else { "" },
            names.join(" ")
        )?;
    } else {
        writeln!(
            out,
            "Channels:          {} (programme, {} substreams): {}",
            names.len(),
            p.subs.len() + 1,
            names.join(" ")
        )?;
    }
    writeln!(
        out,
        "Frames:            {} decoded ({} independent, {} dependent in the file), {} sync errors, {} bytes skipped",
        // a frame of silence has its place and was not decoded
        p.frames - p.concealed,
        p.independent,
        p.dependent,
        sync_errors,
        skipped
    )?;
    writeln!(
        out,
        "Duration:          {} ({} samples)",
        format_duration(duration),
        p.samples
    )?;
    writeln!(
        out,
        "Substreams:        {}",
        p.substreams
            .iter()
            .map(|((t, id), n)| format!("type {t} id {id}: {n}"))
            .collect::<Vec<_>>()
            .join(", ")
    )?;
    if !p.subs.is_empty() {
        writeln!(
            out,
            "Programme:         independent 0: {} acmod {}{}, {} kbit/s -> {}, {} frames",
            syntax_name(h),
            h.acmod,
            if h.lfeon { " + LFE" } else { "" },
            h.bit_rate() / 1000,
            Decoder::channel_names(h).join(" "),
            p.frames
        )?;
        for ((t, id), sub) in &p.subs {
            let kind = if *t == 1 { "dependent" } else { "independent" };
            let map = sub
                .chanmaps
                .keys()
                .map(|m| format!("chanmap 0x{m:04x}"))
                .collect::<Vec<_>>()
                .join(" then ");
            let chans = sub
                .locations
                .iter()
                .map(|c| c.name())
                .collect::<Vec<_>>()
                .join(" ");
            writeln!(
                out,
                "                   {kind} {id}: {} acmod {}{}{} -> {}",
                sub.header.as_ref().map_or("?", |h| syntax_name(h)),
                sub.header.as_ref().map_or(0, |h| h.acmod),
                sub.header
                    .as_ref()
                    .map_or("", |h| if h.lfeon { " + LFE" } else { "" }),
                if map.is_empty() {
                    String::new()
                } else {
                    format!(", {map}")
                },
                if chans.is_empty() { "?" } else { &chans }
            )?;
            let slack = sub
                .slack_bits
                .map_or_else(|| "-".to_string(), |(lo, hi)| format!("{lo} to {hi}"));
            writeln!(
                out,
                "                     {} frames merged, {} CRC failures, {} decode errors, {} frames ending inside the frame tail, {} bits unread",
                sub.frames, sub.crc_failures, sub.decode_errors, sub.tail_overruns, slack
            )?;
            if sub.lfe_implied > 0 {
                writeln!(
                    out,
                    "                     {} frames whose channel map left the LFE implied",
                    sub.lfe_implied
                )?;
            }
        }
    }
    if !p.program.is_clean() {
        writeln!(
            out,
            "Programme faults:  {} dependent frames dropped, {} misaligned, {} channel map errors, {} channels past sixteen, {} layout changes, {} orphan dependents",
            p.program.dependent_dropped,
            p.program.misaligned,
            p.program.location_errors,
            p.program.over_capacity,
            p.program.layout_changes,
            p.program.orphan_dependents
        )?;
    }
    if p.program.duplicate_substream_frames > 0 {
        writeln!(
            out,
            "Repeated frames:   {} substream frames repeated within one group, only the first of each decoded",
            p.program.duplicate_substream_frames
        )?;
    }
    if p.program.stalled_substreams > 0 || p.program.missing_substream_frames > 0 {
        writeln!(
            out,
            "Stalled groups:    {} substreams flushed after they stopped supplying frames, {} substream frames that never came out of their decoder",
            p.program.stalled_substreams, p.program.missing_substream_frames
        )?;
    }
    if p.program.other_program_frames > 0 {
        writeln!(
            out,
            "Other programmes:  {} frames skipped (only the first independent substream is decoded)",
            p.program.other_program_frames
        )?;
    }
    if let Some(programme) = p.decorrelating {
        writeln!(
            out,
            "Decorrelation:     experimental, programme {programme}: {}",
            decorrelation_said(&p.decorrelated)
        )?;
    }
    writeln!(
        out,
        "Dialnorm:          {}",
        p.dialnorm
            .iter()
            .map(|(k, n)| format!("-{k} dB x{n}"))
            .collect::<Vec<_>>()
            .join(", ")
    )?;
    writeln!(out, "Downmix:           {}", downmix_text(&p.downmix))?;
    match joc {
        Some((flag, complexity)) => writeln!(
            out,
            "JOC extension:     flag {}, complexity index {} (addbsi {} bytes)",
            flag,
            complexity,
            meta.addbsi.len()
        )?,
        None => writeln!(
            out,
            "JOC extension:     none (addbsi {} bytes)",
            meta.addbsi.len()
        )?,
    }
    if p.emdf.payload_config_violations > 0 || p.complexity_mismatches > 0 {
        writeln!(
            out,
            "Conformance:       {} payload configuration fields outside TS 103 420 table 56, {} frames whose complexity index breaks clause 8.3",
            p.emdf.payload_config_violations, p.complexity_mismatches
        )?;
    }
    writeln!(
        out,
        "Coding tools:      {} (AHT in {} frames, spectral extension in {}, enhanced coupling in {}, transient pre-noise in {}, delta bit allocation in {})",
        coverage_list(&p.coverage).join(", "),
        p.aht_frames,
        p.spx_frames,
        p.ecpl_frames,
        p.tpnp_frames,
        p.dba_frames
    )?;
    writeln!(
        out,
        "EMDF:              {} frames with skip fields ({} bytes), {} containers, {} frames without one, {} false sync words, payload ids {:?}",
        p.emdf.frames_with_skip,
        p.emdf.skip_bytes,
        p.emdf.containers,
        p.emdf.container_errors,
        p.emdf.false_syncs,
        p.emdf.payload_ids
    )?;
    if p.emdf.protection.containers > 0 {
        // what the containers declare, as `info` says it of a TrueHD stream
        writeln!(out, "Protection:        {}", p.emdf.protection.summary())?;
    }
    // said only where there is one, so that the line of every other stream
    // is the line it was
    let refused = match p.emdf.oamd_unusable {
        0 => String::new(),
        n => format!(", {n} the programme cannot take"),
    };
    writeln!(
        out,
        "Metadata:          {} OAMD payloads ({} errors{refused}), {} JOC payloads",
        p.emdf.oamd_ok, p.emdf.oamd_errors, p.emdf.joc
    )?;
    if p.emdf.joc > 0 {
        let e = &p.emdf;
        // said only where the counter did not simply count on, so that the
        // line of every other stream is the line it was
        let sequence = match (e.joc_seq_restarts, e.joc_seq_gaps) {
            (0, 0) => String::new(),
            (restarts, gaps) => format!(
                " ({restarts} after the first, {gaps} payloads did not follow the one before)"
            ),
        };
        writeln!(
            out,
            "JOC parse:         {} ok, {} errors, {} reserved extensions, {} size mismatches, {} non-zero paddings; dmx configs {:?}; objects per payload {:?}; seq_count 0 in {} payloads{sequence}; clipgain x1000 {:?}",
            e.joc_ok,
            e.joc_errors,
            e.joc_reserved_ext,
            e.joc_size_mismatch,
            e.joc_padding_nonzero,
            e.joc_dmx,
            e.joc_objects,
            e.joc_seq_zero,
            e.joc_clipgain
        )?;
        if reports_clip_gains(e) {
            let rows: Vec<String> = e
                .joc_peak
                .iter()
                .map(|(g, (max, sum, n))| {
                    let gain = f64::from(*g) / 1000.0;
                    format!(
                        "{gain:.3}: peak {max:.2}, mean {:.2}, x gain {:.2} ({n})",
                        sum / *n as f64,
                        max * gain
                    )
                })
                .collect();
            writeln!(out, "JOC clip gain:     {}", rows.join("; "))?;
        }
        if reports_clip_gains(e) && p.heard > 0 {
            let rows: Vec<String> = p
                .core_peak
                .iter()
                .map(|(g, (max, sum, n))| {
                    let gain = f64::from(*g) / 1000.0;
                    format!(
                        "{gain:.3}: core peak {max:.3}, mean {:.3}, x gain {:.3} ({n})",
                        sum / *n as f64,
                        max * gain
                    )
                })
                .collect();
            writeln!(out, "JOC core level:    {}", rows.join("; "))?;
        }
        writeln!(
            out,
            "JOC objects:       bands {:?}; {} sparse, {} dense, {} absent; {} with two data points, {} steep, {} fine-quantized",
            e.joc_bands,
            e.joc_sparse,
            e.joc_dense,
            e.joc_absent_objects,
            e.joc_two_dpoints,
            e.joc_steep,
            e.joc_fine
        )?;
    }
    if p.emdf.oamd_ok > 0 {
        writeln!(
            out,
            "OAMD gain/size:    {} non-unity gains {:?}, {} mutes, {} non-zero sizes",
            p.emdf.oamd_gain_size.gains_db.values().sum::<u64>(),
            p.emdf.oamd_gain_size.gains_db,
            p.emdf.oamd_gain_size.muted,
            p.emdf.oamd_gain_size.sized
        )?;
        crate::scan::print_stale_sizes(p.emdf.oamd_stale_sizes, out)?;
    }
    writeln!(
        out,
        "Integrity:         {} decode errors, {} CRC failures, {} frames ending inside the frame tail",
        p.decode_errors, p.crc_failures, p.tail_overruns
    )?;
    if p.syntax_concealed > 0 && p.heard > 0 {
        // what was written in the place of the frames that would not decode
        writeln!(
            out,
            "Concealed:         {} frame{} of silence ({:.1} ms) where one would not decode, the first frame {}",
            p.syntax_concealed,
            if p.syntax_concealed == 1 { "" } else { "s" },
            p.syntax_concealed as f64 * frame_seconds(h) * 1000.0,
            p.first_syntax_concealed.unwrap_or_default()
        )?;
    }
    print_diagnostics(&p.diag, frame_seconds(h), fail_on, out)?;
    if let Some(e) = p.first_error.as_ref().or(p.emdf.first_error.as_ref()) {
        writeln!(out, "First problem:     {e}")?;
    }
    writeln!(
        out,
        "Speed:             {:.2} s ({:.0}x realtime)",
        elapsed,
        if elapsed > 0.0 {
            duration / elapsed
        } else {
            0.0
        }
    )?;
    Ok(())
}

/// How long one frame group of a stream that opens with `h` lasts.
fn frame_seconds(h: &FrameHeader) -> f64 {
    (h.blocks as f64) * (oadec_eac3::BLOCK_SAMPLES as f64) / f64::from(h.sample_rate)
}

/// The verdict of `verify` at the threshold `fail_on`. At `error`, the
/// threshold it has when it is given none, the counters decide, as they did
/// before a check had a name; the findings are held to them at the end of
/// every pass, so the two readings are one. At any other threshold the worst
/// finding decides.
fn verdict(p: &Pass, sync_errors: u64, skipped: u64, fail_on: Severity) -> bool {
    if fail_on == Severity::Error {
        is_clean(p, sync_errors, skipped)
    } else {
        p.diag.passes(fail_on)
    }
}

/// The `diagnostics` object of the JSON report: the findings of the pass by
/// rule, as `verify` writes them of a TrueHD stream. A finding names its
/// frame group, or the offset in the file where it belongs to none.
fn diagnostics_json(d: &Diag, frame_seconds: f64, fail_on: Severity) -> Value {
    let place = |at: &Location| {
        json!({
            "frame": at.unit,
            "offset": at.offset,
            "substream": at.substream,
            "seconds": at.unit.map(|u| u as f64 * frame_seconds),
        })
    };
    let rules: Vec<Value> = d
        .iter()
        .map(|(rule, t)| {
            let info = rule.info();
            json!({
                "id": info.id,
                "severity": info.severity.name(),
                "delivery": rule.faults_a_delivery(),
                "count": t.count,
                "magnitude": t.magnitude,
                "provenance": info.provenance.iter().map(Provenance::kind).collect::<Vec<_>>(),
                "legacy_counter": info.legacy_counter,
                "first": place(&t.first.at),
                "first_message": t.first.message,
                "last": place(&t.last),
                "listed": t.listed.len(),
                "suppressed": t.suppressed(),
            })
        })
        .collect();
    let findings: Vec<Value> = d
        .iter()
        .flat_map(|(_, t)| t.listed.iter())
        .map(|f| {
            let mut v = place(&f.at);
            v["rule"] = json!(f.rule.info().id);
            v["severity"] = json!(f.rule.info().severity.name());
            v["magnitude"] = json!(f.magnitude);
            v["message"] = json!(f.message);
            v
        })
        .collect();
    let counts: serde_json::Map<String, Value> = Severity::ALL
        .iter()
        .map(|s| (s.name().to_string(), json!(d.count_at(*s))))
        .collect();
    json!({
        "schema": 1,
        "fail_on": fail_on.name(),
        "worst": d.worst().map(Severity::name),
        "max_per_rule": d.max_per_rule(),
        "counts": counts,
        "rules": rules,
        "findings": findings,
    })
}

/// Where a finding is, as the text report says it.
fn place_text(at: &Location, frame_seconds: f64) -> String {
    let mut parts = Vec::new();
    if let Some(frame) = at.unit {
        parts.push(format!("frame {frame}"));
    }
    if let Some(offset) = at.offset {
        parts.push(format!("@0x{offset:X}"));
    }
    if let Some(substream) = at.substream {
        parts.push(format!("ss{substream}"));
    }
    if let Some(frame) = at.unit {
        parts.push(crate::verify::clock(frame as f64 * frame_seconds));
    }
    if parts.is_empty() {
        "--".to_string()
    } else {
        parts.join(" ")
    }
}

/// The `Findings:` and `Rules:` blocks of the text report, as `verify` writes
/// them of a TrueHD stream: every listed finding of a rule that can fail a
/// stream, then one line per rule that fired, at most six of them, the
/// heaviest first. A stream nothing was found in has neither.
fn print_diagnostics(
    d: &Diag,
    frame_seconds: f64,
    fail_on: Severity,
    out: &mut dyn Write,
) -> io::Result<()> {
    if d.is_empty() {
        return Ok(());
    }
    let mut first = true;
    // findings of an info rule are counted below and listed only when the
    // threshold asks for them
    for (rule, t) in d
        .iter()
        .filter(|(r, _)| fail_on == Severity::Info || r.info().severity > Severity::Info)
    {
        for f in &t.listed {
            writeln!(
                out,
                "{}{:<8} {:<26} {}  {}",
                if first {
                    "Findings:          "
                } else {
                    "                   "
                },
                rule.info().severity.name(),
                rule.info().id,
                place_text(&f.at, frame_seconds),
                f.message
            )?;
            first = false;
        }
        if t.suppressed() > 0 {
            writeln!(
                out,
                "                   {}: {} listed, {} more not listed (--max-per-rule), last at {}",
                rule.info().id,
                t.listed.len(),
                t.suppressed(),
                place_text(&t.last, frame_seconds)
            )?;
        }
    }
    let counts = Severity::ALL
        .iter()
        .rev()
        .map(|s| format!("{} {}", d.count_at(*s), s.name()))
        .collect::<Vec<_>>()
        .join(", ");
    writeln!(
        out,
        "Rules:             {counts} (fail on {})",
        fail_on.name()
    )?;
    let mut fired: Vec<_> = d.iter().collect();
    fired.sort_by_key(|(r, _)| core::cmp::Reverse(r.info().severity));
    for (rule, t) in fired.iter().take(6) {
        let span = if t.count > 1 {
            format!(
                "{} .. {}",
                place_text(&t.first.at, frame_seconds),
                place_text(&t.last, frame_seconds)
            )
        } else {
            place_text(&t.first.at, frame_seconds)
        };
        writeln!(
            out,
            "                   {:<8} {:<26} {:>6}x  {}",
            rule.info().severity.name(),
            rule.info().id,
            t.count,
            span
        )?;
    }
    if fired.len() > 6 {
        writeln!(
            out,
            "                   and {} more rules (verify --json)",
            fired.len() - 6
        )?;
    }
    Ok(())
}

/// What a pass over an AC-3 or E-AC-3 stream found: the report `info` and
/// `verify` print, and the verdict of `verify`.
#[derive(Debug)]
pub struct Report {
    name: String,
    // on the heap: a report is handed from frame to frame
    pass: Box<Pass>,
    sync_errors: u64,
    skipped: u64,
    elapsed: f64,
    /// The threshold of the verdict.
    fail_on: Severity,
    /// Where the output of a decode to a file ended because the sampling
    /// frequency changed, and the samples written.
    stopped: Option<(RateStop, u64)>,
    /// Samples of the decoder's delay left out of the output, per channel.
    pub(crate) dropped_delay: u64,
    /// Samples a decode wrote, per channel.
    pub(crate) written: u64,
    /// How long the programme should be, in seconds, if `verify` was told.
    expected_seconds: Option<f64>,
    /// The track of a Matroska file the stream was read from, of a decode.
    pub(crate) track: Option<crate::source::MkvTrack>,
}

/// What `verify` may be told about the rules of an AC-3 family stream.
#[derive(Debug, Clone, Copy)]
pub struct ReportOptions {
    /// The verdict fails when the worst finding is at or above this.
    pub fail_on: Severity,
    /// Findings listed in full per rule; 0 lists every one.
    pub max_per_rule: usize,
    /// Make the samples of every frame, which `verify --decode` asks for.
    pub decode: bool,
    /// The programme reported on, by the substream id of its independent
    /// substream; `None` for programme 0, which is not missed when absent
    /// ([`ProgramConfig::programme`]).
    pub programme: Option<u8>,
    /// Fail the run unless the stream is a primary audio stream of a
    /// Blu-ray Disc (`verify --require-disc bd`, `disc.bd_primary`).
    pub require_bd: bool,
    /// The profiles the stream must fit for the run to pass
    /// (`verify --require-profile`; `disc.bd_secondary`, `profile.atsc`,
    /// `profile.cmaf`).
    pub require_profile: Profiles,
    /// How long the programme should be, in seconds, by whatever it belongs
    /// to; the report has the difference.
    pub expected_seconds: Option<f64>,
}

impl Default for ReportOptions {
    fn default() -> Self {
        Self {
            fail_on: Severity::Error,
            max_per_rule: Diag::DEFAULT_MAX_PER_RULE,
            decode: false,
            programme: None,
            require_bd: false,
            require_profile: Profiles::NONE,
            expected_seconds: None,
        }
    }
}

/// The programme a pass decodes, with the layout it always kept.
fn programme(programme: Option<u8>) -> ProgramConfig {
    ProgramConfig {
        programme,
        ..ProgramConfig::default()
    }
}

/// The decorrelation mode `--decorrelate` asks for.
pub(crate) fn decorrelation(decorrelate: bool) -> oadec_eac3::Decorrelation {
    if decorrelate {
        oadec_eac3::Decorrelation::Experimental
    } else {
        oadec_eac3::Decorrelation::Off
    }
}

/// A programme asked for that the stream does not carry, said as a stream
/// that holds nothing to deliver: no output is kept of it. Any other error
/// of the end of a pass is the error it was.
fn programme_missing(e: Eac3Error) -> anyhow::Error {
    match e {
        Eac3Error::ProgrammeNotFound { wanted, seen } => {
            let carried = if seen.is_empty() {
                "none".to_string()
            } else {
                seen.iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join(", ")
            };
            crate::calls::no_stream(format!(
                "programme {wanted} is not in the stream; the programmes it carries: {carried}"
            ))
        }
        e => e.into(),
    }
}

/// Whether `e` says the stream holds nothing to deliver: no stream at all, or
/// not the programme asked for.
pub(crate) fn holds_nothing(e: &anyhow::Error) -> bool {
    crate::output::causes(e).any(|cause| cause.is::<crate::calls::NoStream>())
}

/// Reads the whole stream to gather what `info` and `verify` report, and
/// prints nothing.
pub fn report(source: &Source) -> Result<Report> {
    report_with(source, &ReportOptions::default())
}

/// [`report`], with the threshold of the verdict and the number of findings
/// a rule lists.
///
/// The stream is read once and not listened to: every frame is parsed to its
/// last bit and its check made, and the transform, which is half of a decode,
/// is not run. One row a report can have is of the samples, the level of the
/// core under each clip gain; it is in the report whose pass was asked to
/// make them, `verify --decode`, and in no other.
pub fn report_with(source: &Source, options: &ReportOptions) -> Result<Report> {
    let started = Instant::now();
    let (p, sync_errors, skipped) = pass_listing(
        source,
        Options {
            samples: options.decode,
            ..Options::default()
        },
        programme(options.programme),
        oadec_eac3::OnCrcError::Decode,
        &|_| true,
        options.max_per_rule,
        |_| Ok(()),
    )?;
    report_of(source.name(), (p, sync_errors, skipped), started, options)
}

/// [`report_with`] of a stream read once from `input`, which reports call
/// `name`.
///
/// # Errors
/// As [`report_with`], and what reading gives.
pub fn report_from<R: Read>(
    name: &str,
    input: crate::pipeline::Once<R>,
    watcher: Option<&std::sync::Arc<dyn crate::source::Watcher>>,
    options: &ReportOptions,
) -> Result<Report> {
    let started = Instant::now();
    let mut walking = WalkStage::new(Walk::new(
        Options {
            samples: options.decode,
            ..Options::default()
        },
        programme(options.programme),
        oadec_eac3::OnCrcError::Decode,
        options.max_per_rule,
    ));
    crate::pipeline::Pass::run(input, name, watcher, &mut [&mut walking])?;
    report_of(name, walking.end()?, started, options)
}

/// The report of a finished pass over the stream reports call `name`.
fn report_of(
    name: &str,
    (mut p, sync_errors, skipped): (Pass, u64, u64),
    started: Instant,
    options: &ReportOptions,
) -> Result<Report> {
    if p.independent + p.dependent == 0 {
        // A sync word opened the file and no whole syncframe followed. A report
        // of nothing reads like a clean stream that holds nothing: the file is
        // not a stream to judge but an unsupported input, exit 2, as it is for
        // every command that reports one.
        return Err(crate::info::no_stream_named(name));
    }
    programme_carried(&p, options.programme)?;
    if options.require_bd {
        p.disc.require(&mut p.diag);
    }
    if !options.require_profile.is_empty() {
        p.profile
            .require(options.require_profile, &mut p.disc, &mut p.diag);
    }
    Ok(Report {
        name: name.to_string(),
        pass: Box::new(p),
        sync_errors,
        skipped,
        elapsed: started.elapsed().as_secs_f64(),
        fail_on: options.fail_on,
        stopped: None,
        dropped_delay: 0,
        written: 0,
        expected_seconds: options.expected_seconds,
        track: None,
    })
}

/// A [`Walk`] lent the syncframes and gaps of a pass over a stream read
/// once, which makes no samples for anyone: what [`pass_listing`] does with
/// the syncframes it reads itself, given up at the first error of a frame,
/// which is kept for the end.
#[derive(Debug)]
pub(crate) struct WalkStage {
    walk: Option<Walk>,
    /// The error that gave the walk up, or what its end came to.
    ended: Option<Result<(Pass, u64, u64)>>,
}

impl WalkStage {
    pub(crate) fn new(walk: Walk) -> Self {
        Self {
            walk: Some(walk),
            ended: None,
        }
    }

    /// The walk of `verify`'s checks ([`stream_check`]), which makes no
    /// samples.
    pub(crate) fn of_checks() -> Self {
        Self::new(Walk::new(
            Options {
                samples: false,
                ..Options::default()
            },
            ProgramConfig::default(),
            oadec_eac3::OnCrcError::Decode,
            Diag::DEFAULT_MAX_PER_RULE,
        ))
    }

    /// What the pass came to: what [`pass_listing`] returns.
    pub(crate) fn end(self) -> Result<(Pass, u64, u64)> {
        self.ended
            .unwrap_or_else(|| Err(anyhow::anyhow!("the pass did not end")))
    }
}

impl crate::pipeline::Stage for WalkStage {
    /// A frame the walk cannot take ends the pass with its error, as it
    /// ends [`pass_listing`].
    fn unit(&mut self, unit: &crate::pipeline::UnitRef<'_>) -> Result<()> {
        if let (Some(walk), Some(header)) = (&mut self.walk, unit.ac3()) {
            walk.frame(unit.offset, unit.bytes, header, &mut |_| Ok(()))?;
        }
        Ok(())
    }

    fn gap(&mut self, gap: &crate::pipeline::Ac3Gap) {
        if let Some(walk) = &mut self.walk {
            walk.gap(gap.offset, gap.sync_error, gap.bytes);
        }
    }

    fn finish(&mut self, end: &crate::pipeline::PassEnd) -> Result<()> {
        if let Some(walk) = self.walk.take() {
            let (_, sync_errors, skipped) = crate::pipeline::ac3_totals(end);
            self.ended = Some(walk.end(sync_errors, skipped, &mut |_| Ok(())));
        }
        Ok(())
    }
}

/// A [`WalkStage`] of `verify`'s checks beside the pass of another command,
/// which, as on a thread of its own, does not end that pass with an error
/// of its own: the error is kept, and is what [`checked`] gives.
#[derive(Debug)]
pub(crate) struct Checking(WalkStage);

impl Checking {
    pub(crate) fn new() -> Self {
        Self(WalkStage::of_checks())
    }

    /// The verdict, as [`stream_check`] gives it.
    pub(crate) fn verdict(self) -> Result<crate::verify::StreamCheck> {
        checked(self.0.end()?)
    }
}

impl crate::pipeline::Stage for Checking {
    fn unit(&mut self, unit: &crate::pipeline::UnitRef<'_>) -> Result<()> {
        if self.0.walk.is_some()
            && let Err(e) = self.0.unit(unit)
        {
            self.0.walk = None;
            self.0.ended = Some(Err(e));
        }
        Ok(())
    }

    fn gap(&mut self, gap: &crate::pipeline::Ac3Gap) {
        self.0.gap(gap);
    }

    fn finish(&mut self, end: &crate::pipeline::PassEnd) -> Result<()> {
        self.0.finish(end)
    }
}

impl Report {
    pub(crate) fn diagnostics(&self) -> &Diag {
        &self.pass.diag
    }

    /// The report of a decode whose pass a stream drove, as [`decode_into`]
    /// gives it; `None` where the stream held no whole syncframe.
    pub(crate) fn delivered(
        name: &str,
        (p, sync_errors, skipped): (Pass, u64, u64),
        elapsed: f64,
    ) -> Option<Self> {
        (p.syncframes() > 0).then(|| Self {
            name: name.to_string(),
            pass: Box::new(p),
            sync_errors,
            skipped,
            elapsed,
            // a decode is given no threshold: the report of its pass has the
            // one `verify` has when it is given none
            fail_on: Severity::Error,
            stopped: None,
            dropped_delay: 0,
            written: 0,
            expected_seconds: None,
            track: None,
        })
    }

    /// The syntax of the first frame that decoded, AC-3 or E-AC-3; `None`
    /// where none did.
    #[must_use]
    pub fn syntax(&self) -> Option<oadec_eac3::Syntax> {
        self.pass.first.as_ref().map(|(header, _)| header.syntax)
    }

    /// Whether every frame decodes, every CRC checks and nothing was skipped:
    /// the verdict of `verify`, at the threshold the report was made with.
    #[must_use]
    pub fn clean(&self) -> bool {
        verdict(&self.pass, self.sync_errors, self.skipped, self.fail_on)
    }

    /// The report as `--json` prints it, or `None` when no frame of the
    /// stream decoded.
    #[must_use]
    pub fn json(&self) -> Option<Value> {
        let mut json = pass_json(
            &self.name,
            &self.pass,
            self.sync_errors,
            self.skipped,
            self.elapsed,
            self.fail_on,
        )?;
        if let Some((seconds, short)) = self.expected_seconds.zip(self.short_of_expected()) {
            json["expected_length"] = json!({ "seconds": seconds, "short_by_samples": short });
        }
        Some(json)
    }

    /// The samples the programme is shorter than it was expected to be, which
    /// are below zero where it is longer.
    fn short_of_expected(&self) -> Option<i64> {
        let (header, _) = self.pass.first.as_ref()?;
        let rate = self.pass.rates.now.unwrap_or(header.sample_rate);
        let short = self.expected_seconds? - self.pass.duration(header);
        Some((short * f64::from(rate)).round() as i64)
    }

    /// Writes the report to `out`, as JSON or as text; a stream without a
    /// frame that decodes is said to `err`.
    ///
    /// # Errors
    /// What writing gives.
    pub fn print(&self, json: bool, out: &mut dyn Write, err: &mut dyn Write) -> io::Result<()> {
        if let Some((stop, written)) = self.stopped {
            stop.print(written, err)?;
        }
        if self.dropped_delay > 0 && !json {
            writeln!(
                err,
                "decoder delay: {} samples left out of the output",
                self.dropped_delay
            )?;
        }
        if json && let Some(report) = self.json() {
            return writeln!(out, "{report}");
        }
        print_pass(
            &self.name,
            &self.pass,
            self.dropped_delay,
            self.sync_errors,
            self.skipped,
            self.elapsed,
            self.fail_on,
            out,
            err,
        )
    }

    /// What a delivery of the stream has to answer for: the faults of the
    /// pass, in the form a delivery reports them.
    #[must_use]
    pub fn findings(&self) -> Findings {
        findings(&self.pass, self.sync_errors, self.skipped)
    }

    /// The samples of the decoder's delay left out of the output, per
    /// channel; 0 where none were.
    #[must_use]
    pub const fn dropped_delay(&self) -> u64 {
        self.dropped_delay
    }

    pub(crate) fn crc_concealed_syncframes(&self) -> u64 {
        self.pass.crc_concealed
    }

    pub(crate) fn silence_left_out_samples(&self) -> u64 {
        self.pass.program.silence_left_out
    }

    /// Whether silence stands in for a syncframe that was not read.
    pub(crate) fn conceals(&self) -> bool {
        self.pass.crc_concealed + self.pass.headers_lost > 0
    }

    /// What the experimental decorrelation did, as the JSON reports say it;
    /// `None` where it was off (`--decorrelate` absent).
    #[must_use]
    pub fn decorrelation(&self) -> Option<Value> {
        decorrelation_json(&self.pass)
    }

    /// Prints where frames are missing, and the line that closes the text of
    /// `verify`.
    pub fn print_verdict(&self, out: &mut dyn Write) -> io::Result<()> {
        self.pass.missing.print(out)?;
        if let Some((seconds, short)) = self.expected_seconds.zip(self.short_of_expected()) {
            let than = match short {
                0 => "as long as the stream".to_string(),
                1.. => format!("{short} samples more than the stream has"),
                _ => format!("{} samples fewer than the stream has", -short),
            };
            writeln!(
                out,
                "Expected:          {}, {than}",
                format_duration(seconds)
            )?;
        }
        writeln!(
            out,
            "Result:            {}",
            if self.clean() { "CLEAN" } else { "PROBLEMS" }
        )?;
        Ok(())
    }
}

/// The checks of `verify` over an AC-3 or E-AC-3 stream: its verdict and the
/// first problem its report names. Given up with an error at the first
/// syncframe at which `go_on` says no.
pub fn stream_check(
    source: &Source,
    go_on: &dyn Fn() -> bool,
) -> Result<crate::verify::StreamCheck> {
    checked(check_pass(source, go_on)?)
}

pub(crate) fn delivery_check(
    source: &Source,
    go_on: &dyn Fn() -> bool,
) -> Result<crate::verify::DeliveryCheck> {
    let pass = check_pass(source, go_on)?;
    let verdict = check_verdict(&pass);
    Ok(crate::verify::DeliveryCheck::new(
        source,
        &pass.0.diag,
        verdict,
    ))
}

/// The verdict of `verify`'s checks from the pass they made.
fn checked(pass: (Pass, u64, u64)) -> Result<crate::verify::StreamCheck> {
    Ok(check_verdict(&pass))
}

fn check_verdict((p, sync_errors, skipped): &(Pass, u64, u64)) -> crate::verify::StreamCheck {
    crate::verify::StreamCheck {
        clean: is_clean(p, *sync_errors, *skipped),
        first_problem: p.first_error.clone().or_else(|| p.emdf.first_error.clone()),
    }
}

/// The pass of [`stream_check`]. What it is read for is a verdict and the
/// first problem, neither of which is of the samples, so it makes none.
fn check_pass(source: &Source, go_on: &dyn Fn() -> bool) -> Result<(Pass, u64, u64)> {
    let unheard = Options {
        samples: false,
        ..Options::default()
    };
    pass_while(
        source,
        unheard,
        ProgramConfig::default(),
        oadec_eac3::OnCrcError::Decode,
        go_on,
        |_| Ok(()),
    )
}

/// Options of `decode` for AC-3 family streams.
#[derive(Debug, Clone, Copy)]
pub struct DecodeOptions {
    pub format: Format,
    pub order: Order,
    /// Leave out the samples of the decoder's delay
    /// ([`crate::api::PcmOptions::drop_decoder_delay`]).
    pub drop_decoder_delay: bool,
    pub dither: bool,
    pub tpnp: bool,
    pub ecpl_full: bool,
    /// Write only the independent substream's channels.
    pub core_only: bool,
    /// The programme decoded; `None` for programme 0
    /// ([`ProgramConfig::programme`]).
    pub programme: Option<u8>,
    /// The experimental decorrelation of the coupled channels
    /// ([`ProgramConfig::decorrelation`]); off when false.
    pub decorrelate: bool,
    /// What the coefficients without bits of a hybrid-transform coupling
    /// channel give ([`ProgramConfig::aht_coupling_fill`]).
    pub aht_coupling_fill: oadec_eac3::frame::AhtCouplingFill,
    /// What to do with E-AC-3 frames that fail their checksum.
    pub on_crc_error: Option<oadec_eac3::OnCrcError>,
    /// Write silence where the JOC sequence counter shows how many frame
    /// groups are missing (`docs/truehd.md`, *Filling what is missing*).
    pub fill_missing: bool,
    /// The sample format written (`--sample-format`); `None` for the 32-bit
    /// floats the decode makes.
    pub sample_format: Option<crate::decode::WavSample>,
    /// A mono file of each channel (`--split-mono`).
    pub split_mono: bool,
    /// A `bext` chunk in a WAVE file (`--bext`), of time reference 0.
    pub bext: bool,
}

/// `oadec decode` for AC-3 family streams: 32-bit float samples, or the
/// sample format asked for, as raw little-endian PCM, WAVE, CAF or Wave64.
pub fn decode(
    source: &Source,
    output: &Path,
    opts: &DecodeOptions,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> Result<bool> {
    let Some(container) = opts.format.container() else {
        bail!("object output of E-AC-3 JOC streams is not implemented yet");
    };
    let input = source
        .output_guard()
        .with_context(|| format!("opening {}", source.name()))?;
    let mut file = crate::decode::PcmFile::deferred(
        output,
        crate::output::PcmForm {
            container,
            sample: opts.sample_format,
            split: opts.split_mono,
            bext: opts.bext,
        },
        input,
    );
    let report = match decode_into(source, opts, &mut file, err) {
        Ok(report) => report,
        Err(e) => {
            // a programme that is not there leaves no file, as a stream that
            // holds nothing does
            if holds_nothing(&e) {
                crate::decode::PcmSink::nothing(&mut file);
            }
            // what the file could not take back goes with the error
            return Err(crate::output::carrying(e, file.given_up()));
        }
    };
    report.print(false, out, err)?;
    for line in file.said() {
        writeln!(err, "{line}")?;
    }
    if let Some(watcher) = source.diagnostic_watcher() {
        crate::verify::visit_diagnostics(&report.pass.diag, |kind, severity, message| {
            watcher.diagnostic(kind, severity, message, None);
        });
        crate::verify::visit_unlisted(&report.pass.diag, |kind, count| {
            watcher.unlisted(kind, count, None);
        });
        crate::decode::diagnose_clipping(watcher, file.clipping(), 0, None);
    }
    let findings = report.findings();
    source.record().found(None, &findings);
    source.record().dropped_delay(None, report.dropped_delay);
    if report.conceals() {
        Ok(
            report_concealment(&findings, report.written > 0, false, err)?
                == crate::integrity::Verdict::Clean,
        )
    } else {
        Ok(findings.report_clean(err)?)
    }
}

/// The programme [`decode_into`] decodes: the one `opts` names, with the
/// decorrelation and the fill of a hybrid-transform coupling channel it asks
/// for.
fn program_config(opts: &DecodeOptions) -> ProgramConfig {
    ProgramConfig {
        decorrelation: decorrelation(opts.decorrelate),
        aht_coupling_fill: opts.aht_coupling_fill,
        ..programme(opts.programme)
    }
}

/// The samples of the decoder's delay at the start of an output, per channel:
/// the first block of a decoder that has decoded nothing yet, half a window
/// over silence, whatever the sampling frequency.
const DECODER_DELAY: u64 = 256;

/// Leaves the decoder's delay out of an output, where that is asked for.
#[derive(Debug)]
pub(crate) struct Delay {
    drops: bool,
    /// Samples still to be left out.
    left: u64,
    /// Samples left out so far.
    pub(crate) dropped: u64,
}

impl Delay {
    /// The delay of a decoder that begins.
    pub(crate) const fn new(drops: bool) -> Self {
        Self {
            drops,
            left: if drops { DECODER_DELAY } else { 0 },
            dropped: 0,
        }
    }

    /// The decoder begins anew, and the output with it.
    pub(crate) const fn restart(&mut self) {
        self.left = Self::new(self.drops).left;
    }

    /// The samples still to be left out.
    pub(crate) const fn left(&self) -> u64 {
        self.left
    }

    /// What is left out of the next `samples` samples.
    pub(crate) fn take(&mut self, samples: u64) -> u64 {
        let cut = self.left.min(samples);
        self.left -= cut;
        self.dropped += cut;
        cut
    }
}

/// Decodes the programme of an AC-3 or E-AC-3 stream into `sink`, as 32-bit
/// float samples, and prints nothing. What the decode has to say while it
/// runs goes to `remarks`, a line at a time.
pub fn decode_into(
    source: &Source,
    opts: &DecodeOptions,
    sink: &mut dyn crate::decode::PcmSink,
    remarks: &mut dyn Write,
) -> Result<Report> {
    let started = Instant::now();
    let mut header_written = false;
    let mut order: Vec<usize> = Vec::new();
    // the channels the output began with, and the silence of a channel a
    // later core does not carry (`fit_channels`)
    let mut opened: Vec<ChannelLoc> = Vec::new();
    let mut silence: Vec<f32> = Vec::new();
    // the bytes of a frame, in a buffer every frame of the delivery uses
    let mut bytes: Vec<u8> = Vec::new();
    let mut written = 0;
    let mut delay = Delay::new(opts.drop_decoder_delay);
    let mut stopped = None;
    let walk = Walk::new(
        Options {
            dither: opts.dither,
            tpnp: opts.tpnp,
            ecpl_full: opts.ecpl_full,
            block_info: false,
            samples: true,
        },
        program_config(opts),
        opts.on_crc_error.unwrap_or_default(),
        Diag::DEFAULT_MAX_PER_RULE,
    )
    .core_only(opts.core_only)
    .limiting_silence(opts.core_only)
    .fill_missing(opts.fill_missing);
    let (p, sync_errors, skipped) = walk_over(source, walk, &|_| true, |frame| {
        // a file has one sampling frequency
        if stopped.is_none() {
            stopped = RateStop::at(frame).map(|stop| (stop, written));
        }
        if stopped.is_some() {
            frame.end_output();
            return Ok(());
        }
        let (chans, pcm) = output_channels(frame, opts.core_only);
        if !header_written {
            order = output_order(&chans, opts.order);
            let ordered: Vec<ChannelLoc> = order.iter().map(|&i| chans[i]).collect();
            let (mask, warning) = channel_mask(&ordered);
            let warning =
                mask_warning(&ordered, warning, sink.splits(), sink.states_the_channels());
            if let Some(warning) = warning {
                writeln!(remarks, "{warning}")?;
            }
            let names: Vec<String> = ordered.iter().map(|c| c.name().to_string()).collect();
            let masks: Vec<u32> = ordered.iter().map(|c| c.wave_mask()).collect();
            sink.channel_names(&names, &masks);
            // the WAVE header waits for the first frame, which says what
            // the file holds
            sink.begin(crate::decode::WavSpec {
                channels: chans.len() as u16,
                rate: frame.core().header.sample_rate,
                mask,
                sample: crate::decode::WavSample::Float32,
            })?;
            opened.clone_from(&chans);
            header_written = true;
        }
        if chans != opened && silence.len() < frame.samples() {
            silence.resize(frame.samples(), 0.0);
        }
        let pcm = fit_channels(&opened, &chans, pcm, &silence);
        interleave(&mut bytes, &pcm, &order, frame.samples());
        // the delay is over before the first place that is filled
        let mut silent = frame.leading_silence - delay.take(frame.leading_silence);
        if let Some((tail, samples)) = tail(frame, opts.core_only, &opened, &order) {
            sink.write(&tail)?;
            silent -= samples;
            written += samples;
        }
        pcm_silence(silent, opened.len(), |chunk| sink.write(chunk))?;
        let cut = delay.take(frame.samples() as u64);
        if cut == frame.samples() as u64 {
            sink.left_out();
        }
        sink.write(&bytes[cut as usize * opened.len() * size_of::<f32>()..])?;
        written += silent + frame.samples() as u64 - cut;
        Ok(())
    })?;
    if p.syncframes() == 0 {
        // No whole syncframe: nothing to deliver and nothing to judge, which is
        // an unusable input (exit 2) and not a faulty run, as in a TrueHD decode.
        sink.nothing();
        return Err(crate::info::no_stream(source));
    }
    programme_carried(&p, opts.programme)?;
    if !header_written {
        sink.nothing();
    }
    if stopped.is_some() {
        sink.ends_early(crate::output::Cut::Layout);
    }
    // a WAVE file an error drops on the way here closes itself
    sink.finish()?;
    Ok(Report {
        name: source.name().to_string(),
        pass: Box::new(p),
        sync_errors,
        skipped,
        elapsed: started.elapsed().as_secs_f64(),
        // a decode is given no threshold: the report of its pass has the
        // one `verify` has when it is given none
        fail_on: Severity::Error,
        stopped,
        dropped_delay: delay.dropped,
        written,
        expected_seconds: None,
        track: source.track().cloned(),
    })
}

/// Options of `compare` for AC-3 family streams.
#[derive(Debug, Clone, Copy)]
pub struct CompareOptions {
    pub order: Order,
    pub tpnp: bool,
    pub ecpl_full: bool,
    /// Compare only the independent substream's channels.
    pub core_only: bool,
    pub report: usize,
    /// Bytes to skip at the start of the reference.
    pub skip: u64,
    pub dither: bool,
    /// List the N (frame, block) pairs with the largest deviation.
    pub worst: usize,
    /// The programme compared; `None` for programme 0
    /// ([`ProgramConfig::programme`]).
    pub programme: Option<u8>,
}

/// Prints the side information of every block of one substream of frame group
/// `index`.
///
/// Groups are counted from 0 and are what clause E.1.3.1.2 describes: an
/// independent substream and the dependent substreams that immediately follow
/// it. `part` selects within the group, 0 being the independent substream, so
/// `--part 1` reads the dependent substream of a 7.1 stream, which is the only
/// way to check a `bsi` path by hand.
pub fn blocks(
    source: &Source,
    index: u64,
    part: usize,
    detail: bool,
    out: &mut dyn Write,
) -> Result<()> {
    let mut group = 0u64;
    let mut in_group = 0usize;
    let mut started = false;
    let mut found = false;
    for_each_frame(source, |offset, bytes, header| {
        if found {
            return Ok(());
        }
        if header.stream_type == oadec_eac3::StreamType::Dependent {
            if !started {
                return Ok(());
            }
            in_group += 1;
        } else {
            if started {
                group += 1;
            }
            started = true;
            in_group = 0;
        }
        if group != index || in_group != part {
            return Ok(());
        }
        found = true;
        let mut noise = oadec_eac3::Noise::default();
        writeln!(
            out,
            "group {index} part {part} at byte {offset}: {} bytes, {:?}",
            header.frame_bytes, header
        )?;
        // the record of every block is what this command prints
        let with_records = Options {
            block_info: true,
            ..Options::default()
        };
        let blocks = match oadec_eac3::Frame::parse_partial(bytes, &mut noise, with_records) {
            Ok(frame) => {
                writeln!(out, "bsi: {:?}", frame.bsi)?;
                writeln!(out, "coverage: {:?}", frame.coverage)?;
                writeln!(
                    out,
                    "crc ok: {}, audio blocks end at bit {} of {}",
                    frame.crc_ok,
                    frame.end_bit,
                    header.frame_bytes * 8
                )?;
                frame.blocks
            }
            Err(partial) => {
                writeln!(out, "bsi: {:?}", partial.bsi)?;
                writeln!(
                    out,
                    "PARSE ERROR after {} blocks at bit {} of {}: {}",
                    partial.blocks.len(),
                    partial.bit,
                    header.frame_bytes * 8,
                    partial.error
                )?;
                if let Some(state) = &partial.state {
                    writeln!(out, "state at failure: {state:?}")?;
                }
                partial.blocks
            }
        };
        for (b, block) in blocks.iter().enumerate() {
            writeln!(out, "block {b}: blksw {:?}", block.blksw)?;
            if let Some(info) = &block.info {
                writeln!(out, "  {info:?}")?;
            }
            for (ch, c) in block.coeffs.iter().enumerate() {
                let peak = c.iter().fold(0.0f64, |m, v| m.max(v.abs()));
                let last = c.iter().rposition(|v| *v != 0.0).map_or(0, |i| i + 1);
                writeln!(out, "  ch {ch}: peak {peak:.6}, {last} coefficients")?;
                if let Some(info) = block.info.as_ref().filter(|_| detail) {
                    let exps = &info.exps[ch];
                    let bap = &info.bap[ch];
                    let shown = exps.len().min(48);
                    writeln!(out, "    exps {:?}", &exps[..shown])?;
                    writeln!(out, "    bap  {:?}", &bap[..shown])?;
                    writeln!(
                        out,
                        "    coef {:?}",
                        c[..shown]
                            .iter()
                            .map(|v| format!("{v:.5}"))
                            .collect::<Vec<_>>()
                    )?;
                }
            }
        }
        Ok(())
    })?;
    if !found {
        bail!("group {index} part {part} not found");
    }
    Ok(())
}

/// The largest deviation of a block of which no sample was compared.
const NOTHING: (f64, usize) = (-1.0, 0);

#[derive(Debug, Clone, Default)]
struct ChannelStats {
    samples: u64,
    max_abs: f64,
    sum_sq_diff: f64,
    sum_sq_ref: f64,
    sum_ref_ours: f64,
    sum_sq_ours: f64,
    over_1e6: u64,
    over_1e4: u64,
    over_1e3: u64,
    over_1e2: u64,
}

/// The samples of one side of a comparison that are not finite: how many, and
/// the first, by its sample and the name of its channel.
#[derive(Debug, Clone, Copy, Default)]
struct NotFinite<'a> {
    count: u64,
    first: Option<(u64, &'a str)>,
}

/// Counts a pair of samples, ours and the reference's, of which either is not
/// finite: no difference or SNR says anything of one.
#[cold]
fn not_finite<'a>(found: &mut [NotFinite<'a>; 2], pair: [f64; 2], at: u64, name: &'a str) {
    for (sample, side) in pair.into_iter().zip(found) {
        if !sample.is_finite() {
            side.count += 1;
            side.first.get_or_insert((at, name));
        }
    }
}

/// What a comparison that matches is called, `None` for one that differs.
///
/// Decoders differ by their dither sequences (clause 6.3.4), so equality is
/// judged on the SNR: 30 dB on every channel is far above any structural
/// decoding error and within the range two conforming decoders show.
fn matched(
    equal_length: bool,
    found: &[NotFinite; 2],
    worst: f64,
    worst_snr: f64,
) -> Option<&'static str> {
    if !equal_length || found.iter().any(|side| side.count > 0) {
        None
    } else if worst <= 1e-4 {
        Some("MATCH (within 1e-4)")
    } else if worst_snr >= 30.0 {
        Some("MATCH (dither-level differences only, SNR at least 30 dB on every channel)")
    } else {
        None
    }
}

/// `oadec compare` for AC-3 family streams against a 32-bit float
/// little-endian reference (for example FFmpeg with `-drc_scale 0`).
pub fn compare(
    source: &Source,
    reference: &Path,
    opts: &CompareOptions,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> Result<bool> {
    let started = Instant::now();
    let file = File::open(reference).with_context(|| format!("opening {}", reference.display()))?;
    let mut reader = BufReader::with_capacity(4 << 20, file);
    if opts.skip > 0 {
        // a seek past the end is no error of its own
        if reader.get_ref().metadata()?.len() < opts.skip {
            bail!("reference shorter than the {} bytes to skip", opts.skip);
        }
        reader.seek(SeekFrom::Start(opts.skip))?;
    }
    let mut order: Vec<usize> = Vec::new();
    let mut opened: Vec<ChannelLoc> = Vec::new();
    let mut silence: Vec<f32> = Vec::new();
    let mut stats: Vec<ChannelStats> = Vec::new();
    let mut names: Vec<&str> = Vec::new();
    let mut ref_exhausted = false;
    let mut ours_samples: u64 = 0;
    let mut ref_samples: u64 = 0;
    // bytes read of the reference that make no whole sample of every channel
    let mut cut: u64 = 0;
    let mut unfit = [NotFinite::default(); 2];
    let mut reported = 0usize;
    let mut rbuf: Vec<u8> = Vec::new();
    let mut frame_index: u64 = 0;
    let mut worst_list: Vec<(f64, u64, usize, usize)> = Vec::new();
    // where the sampling frequency changed first, the samples before it, and
    // how often it did
    let mut rate_change: Option<(RateStop, u64)> = None;
    let mut rate_changes = 0u64;
    let walk = Walk::new(
        Options {
            dither: opts.dither,
            tpnp: opts.tpnp,
            ecpl_full: opts.ecpl_full,
            block_info: false,
            samples: true,
        },
        programme(opts.programme),
        oadec_eac3::OnCrcError::Decode,
        Diag::DEFAULT_MAX_PER_RULE,
    )
    .core_only(opts.core_only);
    let (p, sync_errors, skipped) = walk_over(source, walk, &|_| true, |frame| {
        if let Some(stop) = RateStop::at(frame) {
            rate_changes += 1;
            rate_change.get_or_insert((stop, ours_samples));
        }
        let (chans, pcm) = output_channels(frame, opts.core_only);
        if order.is_empty() {
            names = chans.iter().map(|c| c.name()).collect();
            order = output_order(&chans, opts.order);
            stats = vec![ChannelStats::default(); order.len()];
            opened.clone_from(&chans);
        }
        let n = frame.samples();
        if chans != opened && silence.len() < n {
            silence.resize(n, 0.0);
        }
        let pcm = fit_channels(&opened, &chans, pcm, &silence);
        ours_samples += n as u64;
        if ref_exhausted {
            return Ok(());
        }
        let need = n * order.len() * 4;
        rbuf.resize(need, 0);
        let mut got = 0;
        while got < need {
            let k = reader.read(&mut rbuf[got..])?;
            if k == 0 {
                ref_exhausted = true;
                break;
            }
            got += k;
        }
        let frames_avail = got / (order.len() * 4);
        ref_samples += frames_avail as u64;
        let before = ours_samples - n as u64;
        cut = (got - frames_avail * order.len() * 4) as u64;
        let mut block_worst: Vec<(f64, usize)> = vec![NOTHING; frames_avail.div_ceil(256)];
        for i in 0..frames_avail {
            for (k, &ch) in order.iter().enumerate() {
                let o = (i * order.len() + k) * 4;
                let r = f64::from(f32::from_le_bytes([
                    rbuf[o],
                    rbuf[o + 1],
                    rbuf[o + 2],
                    rbuf[o + 3],
                ]));
                let v = f64::from(pcm[ch][i]);
                let diff = (v - r).abs();
                // finite for any two samples that are: 32 bits widened to 64
                if !diff.is_finite() {
                    not_finite(&mut unfit, [v, r], before + i as u64, names[ch]);
                    continue;
                }
                let s = &mut stats[k];
                if diff > block_worst[i / 256].0 {
                    block_worst[i / 256] = (diff, ch);
                }
                s.samples += 1;
                s.max_abs = s.max_abs.max(diff);
                s.sum_sq_diff += diff * diff;
                s.sum_sq_ref += r * r;
                s.sum_sq_ours += v * v;
                s.sum_ref_ours += r * v;
                // most samples of a match are below the first of these
                if diff > 1e-6 {
                    s.over_1e6 += 1;
                    s.over_1e4 += u64::from(diff > 1e-4);
                    s.over_1e2 += u64::from(diff > 1e-2);
                    if diff > 1e-3 {
                        s.over_1e3 += 1;
                        if reported < opts.report {
                            reported += 1;
                            writeln!(
                                err,
                                "mismatch: sample {} channel {}: ours {v:.7} reference {r:.7}",
                                before + i as u64,
                                names[ch]
                            )?;
                        }
                    }
                }
            }
        }
        if opts.worst > 0 {
            for (b, &(d, ch)) in block_worst.iter().enumerate() {
                worst_list.push((d, frame_index, b, ch));
            }
        }
        frame_index += 1;
        Ok(())
    })?;
    if p.independent + p.dependent == 0 {
        // Nothing framed: the file is not a stream to judge but an unsupported
        // input, exit 2, as it is for every command that reports one.
        return Err(crate::info::no_stream(source));
    }
    let elapsed = started.elapsed().as_secs_f64();
    if opts.worst > 0 {
        worst_list.retain(|block| block.0 >= 0.0);
        worst_list.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));
        writeln!(out, "Worst blocks:")?;
        for (d, f, b, ch) in worst_list.iter().take(opts.worst) {
            writeln!(
                out,
                "  frame {f} block {b} channel {}: max |diff| {d:.4e}",
                names[*ch]
            )?;
        }
    }
    print_pass(
        source.name(),
        &p,
        0,
        sync_errors,
        skipped,
        elapsed,
        Severity::Error,
        out,
        err,
    )?;
    let clean = findings(&p, sync_errors, skipped).report_clean(err)?;
    // drain the rest of the reference to learn its length
    let mut tail = [0u8; 1 << 16];
    let mut extra = 0u64;
    loop {
        let k = reader.read(&mut tail)?;
        if k == 0 {
            break;
        }
        extra += k as u64;
    }
    let row = order.len().max(1) as u64 * 4;
    let ref_total = ref_samples + (cut + extra) / row;
    let odd = (cut + extra) % row;
    let equal_length = ours_samples == ref_total && ours_samples > 0 && odd == 0;
    if ours_samples == 0 {
        // no channels, then, to divide the reference by
        writeln!(
            out,
            "Lengths:           no sample decoded, reference {} bytes",
            cut + extra
        )?;
    } else {
        writeln!(
            out,
            "Lengths:           ours {} samples, reference {} samples{}",
            ours_samples,
            ref_total,
            if equal_length {
                " (equal)"
            } else {
                " (DIFFER)"
            }
        )?;
    }
    if odd > 0 && ours_samples > 0 {
        writeln!(
            out,
            "Left over:         {odd} bytes of the reference from byte {}: no whole sample of {} channels",
            opts.skip + ref_total * row,
            order.len()
        )?;
    }
    for (whose, NotFinite { count, first }) in ["ours", "reference"].into_iter().zip(unfit) {
        if let Some((at, name)) = first {
            writeln!(
                out,
                "Not finite:        {count} samples of {whose}, the first at sample {at} channel {name}"
            )?;
        }
    }
    if let Some((stop, before)) = rate_change {
        writeln!(
            out,
            "Rate changes:      {rate_changes}, the first at sample {before} (byte {}): from {} Hz to {} Hz",
            stop.offset, stop.from, stop.to
        )?;
    }
    writeln!(
        out,
        "Channel   max|diff|   rms diff     SNR dB    gain   >1e-6    >1e-4    >1e-3    >1e-2"
    )?;
    let mut worst = 0.0f64;
    let mut worst_snr = f64::INFINITY;
    for (k, &ch) in order.iter().enumerate() {
        let s = &stats[k];
        if s.samples == 0 {
            writeln!(out, "{:<8} no sample compared", names[ch])?;
            continue;
        }
        let n = s.samples as f64;
        let rms = (s.sum_sq_diff / n).sqrt();
        let snr = if s.sum_sq_diff > 0.0 {
            10.0 * (s.sum_sq_ref / s.sum_sq_diff).log10()
        } else {
            f64::INFINITY
        };
        let gain = if s.sum_sq_ours > 0.0 {
            s.sum_ref_ours / s.sum_sq_ours
        } else {
            0.0
        };
        worst = worst.max(s.max_abs);
        worst_snr = worst_snr.min(snr);
        writeln!(
            out,
            "{:<8} {:>10.3e} {:>10.3e} {:>10.1} {:>7.4} {:>8} {:>8} {:>8} {:>8}",
            names[ch], s.max_abs, rms, snr, gain, s.over_1e6, s.over_1e4, s.over_1e3, s.over_1e2
        )?;
    }
    let matched = matched(equal_length, &unfit, worst, worst_snr);
    writeln!(
        out,
        "Result:            {}",
        match matched {
            // the reference says no rate, and what it holds has one
            Some(_) if rate_change.is_some() =>
                "DIFFERENT (the samples agree, and the sampling frequency changes among them)",
            Some(said) => said,
            None => "DIFFERENT",
        }
    )?;
    Ok(matched.is_some() && rate_change.is_none() && clean)
}

/// A comparison with a sample that is not finite on either side. A decode
/// makes none, so that of ours is given to the count by hand.
#[cfg(test)]
mod r19_not_finite {
    use super::*;

    #[test]
    fn a_sample_of_either_side_or_of_both_is_counted_and_never_matches() {
        let none = [NotFinite::default(); 2];
        assert_eq!(
            matched(true, &none, 0.0, f64::INFINITY),
            Some("MATCH (within 1e-4)")
        );
        assert_eq!(matched(false, &none, 0.0, f64::INFINITY), None);
        for (pair, counts) in [
            ([f64::NAN, 0.5], [2, 0]),
            ([f64::INFINITY, 0.5], [2, 0]),
            ([0.5, f64::NAN], [0, 2]),
            ([f64::NAN, f64::NAN], [2, 2]),
        ] {
            let mut found = [NotFinite::default(); 2];
            not_finite(&mut found, pair, 7, "C");
            not_finite(&mut found, pair, 9, "R");
            assert_eq!(found.map(|side| side.count), counts, "{pair:?}");
            for side in found.iter().filter(|side| side.count > 0) {
                assert_eq!(side.first, Some((7, "C")), "{pair:?}");
            }
            // neither where the rest is equal nor where it is dither
            assert_eq!(matched(true, &found, 0.0, f64::INFINITY), None, "{pair:?}");
            assert_eq!(matched(true, &found, 0.01, 40.0), None, "{pair:?}");
        }
    }

    #[test]
    fn dither_matches_at_30_db_and_no_lower() {
        let none = [NotFinite::default(); 2];
        assert!(matched(true, &none, 0.01, 30.0).is_some_and(|said| said.contains("dither")));
        assert_eq!(matched(true, &none, 0.01, 29.9), None);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Writes `n` bits of `value` at bit offset `at`.
    fn put_bits(buf: &mut [u8], at: usize, n: u32, value: u32) {
        for i in 0..n as usize {
            let bit = (value >> (n as usize - 1 - i)) & 1 == 1;
            let p = at + i;
            let mask = 1u8 << (7 - p % 8);
            if bit {
                buf[p / 8] |= mask;
            } else {
                buf[p / 8] &= !mask;
            }
        }
    }

    /// Bit offset in the frame of the first field of its JOC payload, if it
    /// carries one.
    fn joc_payload_bit(frame: &oadec_eac3::Frame) -> Option<usize> {
        for (skip, &skip_bit) in frame.skip_fields.iter().zip(&frame.skip_bits) {
            for (i, candidate) in oadec_emdf::container::candidates(skip) {
                let Ok((c, _)) = candidate else { continue };
                for p in &c.payloads {
                    if p.id == oadec_emdf::container::PAYLOAD_ID_JOC {
                        return Some(skip_bit + 8 * i + p.data_bit);
                    }
                }
            }
        }
        None
    }

    /// A substream that declares the JOC extension in its `addbsi` carries an
    /// EMDF container in every frame (TS 103 420 clauses 8.2 and 8.3.1), so a
    /// frame with no skip field at all has lost one. The scan returned before
    /// counting when the skip bytes totalled zero, which left `verify` clean
    /// over the loss while the object decode held the matrices of the frame
    /// before it. Round 7 of the review loop found it (R7F1).
    #[test]
    fn a_frame_without_skip_fields_loses_a_container_where_emdf_is_declared() {
        let mut declared = EmdfStats::default();
        declared.scan(7, &[], true, &mut Diag::default());
        assert_eq!(declared.container_errors, 1);
        assert_eq!(declared.first_missing, Some(7));
        assert_eq!(
            (declared.frames_with_skip, declared.skip_bytes),
            (0, 0),
            "there were no skip bytes to count"
        );

        // A frame of a stream that carries no EMDF has lost nothing: most
        // AC-3 and E-AC-3 frames carry no skip field, and two AC-3 clips of
        // the corpus fill theirs with something else entirely.
        let mut plain = EmdfStats::default();
        plain.scan(7, &[], false, &mut Diag::default());
        assert_eq!(plain.container_errors, 0);
        assert_eq!(plain.first_missing, None);
    }

    /// Every input the exit code is decided from, one at a time.
    ///
    /// This function had no test at all: a mutation pass short-circuited it to
    /// `true` and nothing failed. It is what turns a pass over a stream into an
    /// exit code, and the second defect of this round was that corruption
    /// reached the counters and not the exit. The list is the whole content, so
    /// the list is what is pinned.
    #[test]
    fn every_input_to_the_verdict_can_make_a_stream_unclean() {
        assert!(is_clean(&Pass::default(), 0, 0), "an empty pass is clean");
        assert!(
            !is_clean(&Pass::default(), 1, 0),
            "a sync error left it clean"
        );
        assert!(
            !is_clean(&Pass::default(), 0, 1),
            "skipped bytes left it clean"
        );

        type Set = fn(&mut Pass);
        let unclean: [(&str, Set); 12] = [
            ("decode_errors", |p| p.decode_errors = 1),
            ("crc_failures", |p| p.crc_failures = 1),
            ("tail_overruns", |p| p.tail_overruns = 1),
            ("emdf.oamd_errors", |p| p.emdf.oamd_errors = 1),
            ("emdf.oamd_unusable", |p| p.emdf.oamd_unusable = 1),
            ("emdf.joc_errors", |p| p.emdf.joc_errors = 1),
            ("emdf.joc_reserved_ext", |p| p.emdf.joc_reserved_ext = 1),
            ("emdf.payload_config_violations", |p| {
                p.emdf.payload_config_violations = 1
            }),
            ("complexity_mismatches", |p| p.complexity_mismatches = 1),
            ("emdf.joc_size_mismatch", |p| p.emdf.joc_size_mismatch = 1),
            ("emdf.container_errors", |p| {
                p.emdf.containers = 1;
                p.emdf.container_errors = 1
            }),
            ("program.dependent_dropped", |p| {
                p.program.dependent_dropped = 1
            }),
        ];
        for (name, set) in unclean {
            let mut pass = Pass::default();
            set(&mut pass);
            assert!(
                !is_clean(&pass, 0, 0),
                "{name} left the stream looking clean"
            );
        }

        // a fault in a dependent substream counts as much as one in the core
        for (name, set) in [
            (
                "decode_errors",
                (|s: &mut SubStats| s.decode_errors = 1) as fn(&mut SubStats),
            ),
            ("crc_failures", |s: &mut SubStats| s.crc_failures = 1),
            ("tail_overruns", |s: &mut SubStats| s.tail_overruns = 1),
        ] {
            let mut pass = Pass::default();
            let mut sub = SubStats::default();
            set(&mut sub);
            pass.subs.insert((1, 0), sub);
            assert!(
                !is_clean(&pass, 0, 0),
                "a dependent substream's {name} left the stream clean"
            );
        }

        // and a second programme is legal, so it does not
        let mut other = Pass::default();
        other.program.other_program_frames = 1;
        assert!(
            is_clean(&other, 0, 0),
            "a second programme should not make a stream unclean"
        );
    }

    /// Clause 8.3.2.2 of TS 103 420, both halves: the index equals the OAMD
    /// object total, and it is at most 16.
    #[test]
    fn the_complexity_index_is_the_oamd_object_total_and_at_most_16() {
        assert_eq!(complexity_problem(16, 16), None);
        assert_eq!(
            complexity_problem(12, 12),
            None,
            "title-137-head-joc384 declares 12"
        );
        assert_eq!(
            complexity_problem(15, 16).as_deref(),
            Some("complexity_index_type_a 15 differs from the OAMD object total 16 (clause 8.3)")
        );
        assert_eq!(
            complexity_problem(17, 17).as_deref(),
            Some("complexity_index_type_a 17 exceeds 16 (clause 8.3)")
        );
    }

    /// Skip fields may carry other data: two AC-3 clips of the corpus fill them
    /// in some 1 100 frames without a single EMDF container. A frame whose skip
    /// fields hold no container that opens is a fault only in a stream that
    /// carries EMDF, where it means a container was lost; counted anywhere else
    /// it called clean AC-3 streams non-conformant.
    #[test]
    fn skip_fields_that_carry_no_emdf_are_not_a_fault() {
        let mut plain = Pass::default();
        plain.emdf.frames_with_skip = 1099;
        plain.emdf.container_errors = 1099;
        assert!(
            is_clean(&plain, 0, 0),
            "verify called a stream without EMDF non-conformant"
        );
        assert!(
            findings(&plain, 0, 0).is_clean(),
            "a delivery failed on a stream without EMDF"
        );
        let mut lost = Pass::default();
        lost.emdf.containers = 62;
        lost.emdf.container_errors = 1;
        assert!(!is_clean(&lost, 0, 0), "a lost container left verify clean");
        assert!(
            !findings(&lost, 0, 0).is_clean(),
            "a lost container left a delivery clean"
        );
    }

    /// A payload configuration outside table 56 and a complexity index that
    /// disagrees with the OAMD make a file non-conformant and change nothing
    /// that was delivered, so, like a tail overrun, they fail `verify` and not
    /// a delivery.
    #[test]
    fn the_checks_of_clause_8_fail_verify_and_not_a_delivery() {
        let mut table_56 = Pass::default();
        table_56.emdf.payload_config_violations = 1;
        let complexity = Pass {
            complexity_mismatches: 1,
            ..Pass::default()
        };
        for (name, pass) in [("table 56", table_56), ("complexity", complexity)] {
            assert!(!is_clean(&pass, 0, 0), "{name} left verify clean");
            let f = findings(&pass, 0, 0);
            assert!(f.is_clean(), "{name} failed a delivery: {f:?}");
        }
    }

    /// A frame that ends inside its own tail is out of spec and decodes to
    /// audio FFmpeg, Dolby and oadec agree on (`docs/eac3.md`), so a delivery
    /// counts and prints it without failing on it, while `verify` still calls
    /// the file non-conformant (`docs/exit-codes.md`). `findings` noted both
    /// tail counters, so `decode` and `compare` exited 7 on exactly the frame
    /// the policy was written about.
    #[test]
    fn a_tail_overrun_alone_fails_verify_and_not_a_delivery() {
        let core = Pass {
            tail_overruns: 1,
            first_error: Some("frame 224: the audio blocks end inside the frame tail".into()),
            ..Pass::default()
        };
        assert!(
            !is_clean(&core, 0, 0),
            "verify must still call the file non-conformant"
        );
        let f = findings(&core, 0, 0);
        assert!(
            f.is_clean(),
            "a delivery failed on a tail overrun alone: {f:?}"
        );

        let mut dependent = Pass::default();
        dependent.subs.insert(
            (1, 0),
            SubStats {
                tail_overruns: 1,
                ..SubStats::default()
            },
        );
        assert!(!is_clean(&dependent, 0, 0));
        let f = findings(&dependent, 0, 0);
        assert!(
            f.is_clean(),
            "a delivery failed on a dependent substream's tail overrun alone: {f:?}"
        );

        // beside a real fault the delivery fails, and names the fault first
        let both = Pass {
            tail_overruns: 1,
            crc_failures: 1,
            first_error: Some("frame 5: the audio blocks end inside the frame tail".into()),
            first_fault: Some("frame 22: CRC failure".into()),
            ..Pass::default()
        };
        let f = findings(&both, 0, 0);
        assert!(!f.is_clean());
        let shown = format!("{f:?}");
        assert!(
            shown.contains("frame 22: CRC failure") && !shown.contains("frame tail"),
            "the delivery's first problem is not its first fault: {shown}"
        );
    }

    /// Every frame of a pass over `stream` and every run of bytes that is no
    /// frame, with the three totals, read `read_bytes` at a time.
    ///
    /// A run is the gaps that touch, put together. The reader reports a run
    /// longer than its buffer holds in pieces, one a filling, and only the
    /// piece that ends at a sync word as a sync error: how many gaps a run
    /// is reported in is a matter of where the reads fall, and where the run
    /// is and how long are not.
    #[allow(
        clippy::type_complexity,
        reason = "the two lists and the totals of one pass"
    )]
    fn read_in_pieces(
        stream: &[u8],
        read_bytes: usize,
    ) -> (Vec<(u64, usize)>, Vec<(u64, u64)>, (u64, u64, u64)) {
        let source = Source::memory("a stream", stream.to_vec());
        let mut frames = Vec::new();
        let mut gaps: Vec<(u64, bool, u64)> = Vec::new();
        let totals = frames_and_gaps(
            &source,
            read_bytes,
            |offset, bytes, header| {
                assert_eq!(bytes.len(), header.frame_bytes);
                assert_eq!(
                    bytes,
                    &stream[offset as usize..offset as usize + bytes.len()],
                    "the frame at {offset} is the bytes of the stream there"
                );
                frames.push((offset, bytes.len()));
                Ok(())
            },
            |offset, sync_error, bytes| gaps.push((offset, sync_error, bytes)),
        )
        .expect("a pass over bytes in memory");
        // the calls add up to the totals, as the reader says they do
        assert_eq!(
            totals.1,
            gaps.iter().filter(|(_, sync_error, _)| *sync_error).count() as u64
        );
        assert_eq!(
            totals.2,
            gaps.iter().map(|(_, _, bytes)| *bytes).sum::<u64>()
        );
        let mut runs: Vec<(u64, u64)> = Vec::new();
        for (offset, _, bytes) in gaps {
            match runs.last_mut() {
                Some((begin, len)) if *begin + *len == offset => *len += bytes,
                // a gap of no bytes is the end of the stream, found by a
                // read that gave nothing: no run
                _ if bytes > 0 => runs.push((offset, bytes)),
                _ => {}
            }
        }
        (frames, runs, totals)
    }

    /// The reader takes its frames out of a buffer it fills as it goes, and
    /// what it hands out is a matter of the stream and not of where the
    /// reads fall. The fixture is 63 frames of 1 792 bytes; here it is read
    /// whole and in pieces down to a single byte, which fills the buffer
    /// from once to a hundred thousand times.
    #[test]
    fn the_frames_of_a_stream_do_not_depend_on_how_it_is_read() {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../oadec-cli/tests/fixtures/authored-scene.ec3"
        );
        let stream = std::fs::read(path).expect("the fixture");
        let whole = read_in_pieces(&stream, READ_BYTES);
        let frames: Vec<(u64, usize)> = (0..63).map(|k| (k * 1792, 1792)).collect();
        assert_eq!(whole, (frames, Vec::new(), (63, 0, 0)));
        for read_bytes in [1, 7, 100, 1791, 1792, 1793, 4095, 4096, 4097, 5000, 100_000] {
            assert_eq!(
                read_in_pieces(&stream, read_bytes),
                whole,
                "{read_bytes} bytes a read"
            );
        }
    }

    /// And so are the places where a stream is no frame. Bytes that are no
    /// frame stand before the first frame and twice between frames, and the
    /// stream ends in half a frame. The reader takes a frame when a sync
    /// word follows it or the stream ends there, so the frame before a run
    /// of other bytes goes with the run, and the one before the half frame,
    /// which begins as a frame does, is taken. What is pinned here is what
    /// the reader did before its buffer had a cursor. The reads are of 4 096
    /// bytes and more, which is what the reader keeps ahead of itself: with
    /// less it may not have the two bytes after a frame to look at.
    #[test]
    fn the_gaps_of_a_stream_do_not_depend_on_how_it_is_read() {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../oadec-cli/tests/fixtures/authored-scene.ec3"
        );
        let clean = std::fs::read(path).expect("the fixture");
        const FRAME: usize = 1792;
        // bytes with no sync word in them, of three lengths: one under a
        // frame, one over the 4 096 bytes kept ahead, and one longer than
        // the smaller reads below
        let other = |n: usize| -> Vec<u8> { (0..n).map(|i| (i % 7) as u8 + 1).collect() };
        let mut stream = other(300);
        stream.extend_from_slice(&clean[..10 * FRAME]);
        stream.extend(other(5000));
        stream.extend_from_slice(&clean[10 * FRAME..20 * FRAME]);
        stream.extend(other(9000));
        stream.extend_from_slice(&clean[20 * FRAME..30 * FRAME]);
        stream.extend_from_slice(&clean[..FRAME / 2]);

        let whole = read_in_pieces(&stream, READ_BYTES);
        let (frames, runs, totals) = &whole;
        // nine frames of the first ten and of the second, whose tenth has
        // other bytes behind it, and all of the last ten
        let taken = [
            (300, 9),
            (300 + 10 * FRAME + 5000, 9),
            (300 + 20 * FRAME + 14_000, 10),
        ];
        let expected: Vec<(u64, usize)> = taken
            .iter()
            .flat_map(|&(at, n)| (0..n).map(move |k| ((at + k * FRAME) as u64, FRAME)))
            .collect();
        assert_eq!(frames, &expected);
        // the bytes before the first frame; a frame and the bytes behind it,
        // twice; the half frame
        assert_eq!(
            runs,
            &[
                (0, 300),
                ((300 + 9 * FRAME) as u64, (FRAME + 5000) as u64),
                ((300 + 19 * FRAME + 5000) as u64, (FRAME + 9000) as u64),
                ((stream.len() - FRAME / 2) as u64, (FRAME / 2) as u64),
            ]
        );
        // The frame refused is a sync error and what follows it another, as
        // are the bytes before the first frame; the half frame is none.
        assert_eq!(
            *totals,
            (28, 5, (300 + 2 * FRAME + 14_000 + FRAME / 2) as u64)
        );

        for read_bytes in [4096, 4097, 5000, 6000, 9001, 20_000, 100_000] {
            assert_eq!(
                read_in_pieces(&stream, read_bytes),
                whole,
                "{read_bytes} bytes a read"
            );
        }
    }

    /// A sync word cut by the end of what a read gave begins a frame as any
    /// other does, in a file and in what arrives, whether damage is concealed
    /// or not. Bytes that only begin as one does are skipped, to the last.
    #[test]
    fn r22_p6_a_sync_word_cut_by_a_read_loses_no_frame() {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../oadec-cli/tests/fixtures/authored-scene.ec3"
        );
        let clean = std::fs::read(path).expect("the fixture");
        let clean = &clean[..5 * 1792];
        for read_bytes in [4096, 5000, READ_BYTES] {
            // the first byte of the sync word is the last of a window
            for windows in [1, 2] {
                let junk = windows * read_bytes - 1;
                let mut stream = vec![1; junk];
                if windows == 2 {
                    stream[read_bytes - 1] = 0x0B;
                }
                stream.extend_from_slice(clean);
                let at = format!("{windows} reads of {read_bytes}");
                let file = told_by_the_file(&stream, read_bytes);
                let frames = file.0.iter().filter(|t| matches!(t, Told::Frame(..)));
                let want: Vec<_> = (0..5)
                    .map(|n| Told::Frame((junk + n * 1792) as u64, 1792))
                    .collect();
                assert!(frames.eq(&want), "{at}: {:?}", file.0);
                assert_eq!(file.2, junk as u64, "{at}");
                for conceals in [false, true] {
                    for piece in [4099, usize::MAX] {
                        let splitter = Splitter::new(read_bytes).concealing(conceals);
                        let split = told_by(splitter, &stream, piece);
                        assert_eq!(split, file, "{at}, {conceals}, pieces of {piece}");
                    }
                }
            }
            // and at the end of the stream
            for more in [0, 1] {
                let mut stream = vec![1; read_bytes + more];
                *stream.last_mut().unwrap() = 0x0B;
                let file = told_by_the_file(&stream, read_bytes);
                assert_eq!((file.1, file.2), (0, stream.len() as u64));
                assert_eq!(told_by_the_splitter(&stream, read_bytes, 4099), file);
            }
            // which is known before those bytes are looked at
            let stream = [&clean[..1792], &[1; 20], &[0x0B]].concat();
            let file = told_by_the_file(&stream, read_bytes);
            assert_eq!(file.2, stream.len() as u64, "{:?}", file.0);
            assert_eq!(told_by_the_splitter(&stream, read_bytes, 4099), file);
        }
    }

    /// Everything the reader of a file tells, call by call.
    #[derive(Debug, PartialEq, Eq)]
    enum Told {
        Frame(u64, usize),
        Lost(u64, usize),
        Gap(u64, bool, u64),
    }

    fn told_by_the_file(stream: &[u8], read_bytes: usize) -> (Vec<Told>, u64, u64) {
        let source = Source::memory("a stream", stream.to_vec());
        let told = std::cell::RefCell::new(Vec::new());
        let (_, sync_errors, skipped) = frames_and_gaps(
            &source,
            read_bytes,
            |offset, bytes, _| {
                told.borrow_mut().push(Told::Frame(offset, bytes.len()));
                Ok(())
            },
            |offset, sync_error, bytes| {
                told.borrow_mut().push(Told::Gap(offset, sync_error, bytes));
            },
        )
        .expect("a pass over bytes in memory");
        (told.into_inner(), sync_errors, skipped)
    }

    fn told_by_the_splitter(
        stream: &[u8],
        read_bytes: usize,
        piece: usize,
    ) -> (Vec<Told>, u64, u64) {
        told_by(Splitter::new(read_bytes), stream, piece)
    }

    fn told_by(mut splitter: Splitter, stream: &[u8], piece: usize) -> (Vec<Told>, u64, u64) {
        let mut told = Vec::new();
        let take = |splitter: &mut Splitter, told: &mut Vec<Told>| loop {
            match splitter.next() {
                Split::Frame { offset, bytes, .. } => {
                    assert_eq!(
                        bytes,
                        &stream[offset as usize..offset as usize + bytes.len()]
                    );
                    told.push(Told::Frame(offset, bytes.len()));
                }
                Split::Lost(LostFrame { offset, bytes, .. }) => {
                    assert_eq!(
                        bytes,
                        &stream[offset as usize..offset as usize + bytes.len()]
                    );
                    told.push(Told::Lost(offset, bytes.len()));
                }
                Split::Gap {
                    offset,
                    sync_error,
                    bytes,
                } => told.push(Told::Gap(offset, sync_error, bytes)),
                Split::Wait | Split::End => return,
            }
        };
        for chunk in stream.chunks(piece.max(1)) {
            splitter.push(chunk);
            take(&mut splitter, &mut told);
        }
        splitter.finish();
        take(&mut splitter, &mut told);
        assert!(matches!(splitter.next(), Split::End));
        (told, splitter.sync_errors, splitter.skipped)
    }

    fn name_of_reads(read_bytes: usize, piece: usize, name: &str) -> String {
        format!("{name}: reads of {read_bytes}, pieces of {piece}")
    }

    /// A stream pushed in pieces is split as the reader of a file splits the
    /// same bytes: the same frames, the same gaps told in the same calls,
    /// whatever the size of its reads and wherever the pieces are cut. The
    /// stream is the one above, with bytes that are no frame in three places
    /// and a half frame at its end, and the reads are small enough for the
    /// runs of those bytes to be told in several gaps.
    #[test]
    fn a_stream_pushed_in_pieces_is_split_as_its_file_is_read() {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../oadec-cli/tests/fixtures/authored-scene.ec3"
        );
        let clean = std::fs::read(path).expect("the fixture");
        const FRAME: usize = 1792;
        let other = |n: usize| -> Vec<u8> { (0..n).map(|i| (i % 7) as u8 + 1).collect() };
        let mut gappy = other(300);
        gappy.extend_from_slice(&clean[..10 * FRAME]);
        gappy.extend(other(5000));
        gappy.extend_from_slice(&clean[10 * FRAME..20 * FRAME]);
        gappy.extend(other(9000));
        gappy.extend_from_slice(&clean[20 * FRAME..30 * FRAME]);
        gappy.extend_from_slice(&clean[..FRAME / 2]);
        let mut damaged = clean.clone();
        for at in [5, 3 * FRAME + 2, 20_000, 50_001] {
            damaged[at] ^= 0x77;
        }
        // a sync word cut by every read of seven bytes
        let mut straddled = other(13);
        straddled.extend_from_slice(&clean[..4 * FRAME]);
        for (name, stream) in [
            ("clean", &clean),
            ("gappy", &gappy),
            ("damaged", &damaged),
            ("straddled", &straddled),
        ] {
            for read_bytes in [1, 7, 100, 4096, 4097, 5000, 9001, READ_BYTES] {
                let file = told_by_the_file(stream, read_bytes);
                for piece in [1, 3, 1792, 4099, usize::MAX] {
                    let split = told_by_the_splitter(stream, read_bytes, piece);
                    let at = name_of_reads(read_bytes, piece, name);
                    let first = split.0.iter().zip(&file.0).position(|(a, b)| a != b);
                    assert_eq!(
                        first.map(|i| (&split.0[i], &file.0[i])),
                        None,
                        "{at}: the first call that differs"
                    );
                    assert_eq!(split, file, "{at}");
                }
            }
        }
    }

    /// So a stream whose damaged syncframes are concealed, whatever is wrong
    /// with it; and one with nothing wrong, and one of AC-3, is split as it is
    /// without.
    #[test]
    fn a_stream_that_is_concealed_is_split_the_same_in_any_pieces() {
        let fixture = |name: &str| {
            let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/../oadec-eac3/tests/fixtures/");
            std::fs::read(format!("{dir}{name}")).expect("the fixture")
        };
        let told_by_the_file = |stream: &[u8], read_bytes| {
            let source = Source::memory("a stream", stream.to_vec());
            let mut told = Vec::new();
            let (_, sync_errors, skipped) = cut_concealing(
                &source,
                read_bytes,
                || Ok(()),
                |cut| {
                    told.push(match cut {
                        Cut::Frame(input) if input.is_lost() => {
                            Told::Lost(input.offset(), input.bytes().len())
                        }
                        Cut::Frame(input) => Told::Frame(input.offset(), input.bytes().len()),
                        Cut::Gap {
                            offset,
                            sync_error,
                            bytes,
                        } => Told::Gap(offset, sync_error, bytes),
                    });
                    Ok(())
                },
            )
            .expect("a pass over bytes in memory");
            (told, sync_errors, skipped)
        };
        let ac3 = fixture("ac3-20-coupled.ac3");
        let clean = fixture("eac3-71-tones.ec3");
        const PAIR: usize = 2292 + 1804;
        let core = 12 * PAIR;
        let mut damaged = clean.clone();
        // a core, a dependent, a size that takes in what follows, and bytes
        // from the middle of one frame to the middle of another
        damaged[core] = 0;
        damaged[core + PAIR + 2292 + 2] |= 0xC0;
        damaged[core + 3 * PAIR + 2] |= 7;
        damaged[core + 6 * PAIR + 500..core + 8 * PAIR + 100].fill(0);
        let mut junk = clean.clone();
        junk.splice(core..core, vec![1; 700]);
        let mut cut = clean[..core].to_vec();
        cut.extend_from_slice(&[&[0; 8], &clean[core + 8..core + 2292]].concat());
        let mut ac3_damaged = ac3.clone();
        ac3_damaged[20_000..20_009].fill(0);
        for (name, stream, lost) in [
            ("clean", &clean, 0),
            ("AC-3", &ac3, 0),
            ("AC-3, damaged", &ac3_damaged, 0),
            ("damaged", &damaged, 8),
            ("junk", &junk, 0),
            ("cut", &cut, 1),
        ] {
            let whole = told_by_the_file(stream, READ_BYTES);
            let told = |told: &Told| matches!(told, Told::Lost(..));
            assert_eq!(whole.0.iter().filter(|&t| told(t)).count(), lost, "{name}");
            if !matches!(name, "damaged" | "junk" | "cut") {
                assert_eq!(whole, told_by_the_splitter(stream, READ_BYTES, 1 << 20));
            }
            for read_bytes in [1, 4096, 9001] {
                let of = |piece| {
                    let splitter = Splitter::new(read_bytes).concealing(true);
                    told_by(splitter, stream, piece)
                };
                let whole = of(usize::MAX);
                assert_eq!(told_by_the_file(stream, read_bytes), whole);
                for piece in [1, 7, 4096] {
                    let at = name_of_reads(read_bytes, piece, name);
                    assert_eq!(of(piece), whole, "{at}");
                }
            }
        }
    }

    /// The buffer is filled behind what is left in it: the bytes taken are
    /// given up, the bytes not yet taken stay, and a source at its end adds
    /// nothing and says so.
    #[test]
    fn filling_the_buffer_gives_up_what_was_taken_and_keeps_the_rest() {
        let mut from: &[u8] = &[10, 11, 12, 13, 14];
        let mut buf = vec![1u8, 2, 3, 4];
        let mut at = 3;
        assert!(fill(&mut buf, &mut at, &mut from, 2).unwrap());
        assert_eq!((buf.as_slice(), at), (&[4u8, 10, 11][..], 0));
        at = 1;
        assert!(fill(&mut buf, &mut at, &mut from, 100).unwrap());
        assert_eq!((buf.as_slice(), at), (&[10u8, 11, 12, 13, 14][..], 0));
        at = 5;
        assert!(!fill(&mut buf, &mut at, &mut from, 100).unwrap());
        assert_eq!((buf.as_slice(), at), (&[][..], 0));
    }

    /// The bytes of a delivery: a sample of every channel in turn, in the
    /// order asked for, each a 32-bit float with its low byte first. The
    /// buffer is the frame it was last given, whatever it held before.
    #[test]
    fn the_bytes_of_a_frame_are_a_sample_of_every_channel_in_turn() {
        let channels: [&[f32]; 3] = [
            &[1.0, 2.0, 3.0],
            &[10.0, 20.0, 30.0],
            &[100.0, 200.0, 300.0],
        ];
        let floats = |bytes: &[u8]| -> Vec<f32> {
            let (floats, rest) = bytes.as_chunks::<4>();
            assert!(rest.is_empty());
            floats.iter().map(|b| f32::from_le_bytes(*b)).collect()
        };
        let mut bytes = Vec::new();
        interleave(&mut bytes, &channels, &[2, 0, 1], 3);
        assert_eq!(
            floats(&bytes),
            [100.0, 1.0, 10.0, 200.0, 2.0, 20.0, 300.0, 3.0, 30.0]
        );
        // a shorter frame of fewer channels, in the buffer of the longer one
        interleave(&mut bytes, &channels, &[1, 0], 2);
        assert_eq!(floats(&bytes), [10.0, 1.0, 20.0, 2.0]);
        // and a longer one again: nothing of either is left in it
        interleave(&mut bytes, &channels, &[0, 1, 2], 3);
        assert_eq!(
            floats(&bytes),
            [1.0, 10.0, 100.0, 2.0, 20.0, 200.0, 3.0, 30.0, 300.0]
        );
        // no channels, and no samples, are no bytes
        interleave(&mut bytes, &channels, &[], 3);
        assert!(bytes.is_empty());
        interleave(&mut bytes, &channels, &[0], 0);
        assert!(bytes.is_empty());
        // the low byte first
        interleave(&mut bytes, &channels, &[0], 1);
        assert_eq!(bytes, [0x00, 0x00, 0x80, 0x3f]);
    }

    /// The record of a block is made where it is asked for and nowhere else,
    /// and asking for it changes nothing else of a frame.
    #[test]
    fn a_block_keeps_its_record_only_where_it_is_asked_for() {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../oadec-cli/tests/fixtures/authored-scene.ec3"
        );
        let stream = std::fs::read(path).expect("the fixture");
        let parsed = |options: Options| {
            let mut noise = oadec_eac3::Noise::default();
            oadec_eac3::Frame::parse(&stream[..1792], &mut noise, options).expect("a frame")
        };
        let plain = parsed(Options::default());
        assert_eq!(plain.blocks.len(), 6);
        assert!(plain.blocks.iter().all(|b| b.info.is_none()));
        let recorded = parsed(Options {
            block_info: true,
            ..Options::default()
        });
        for (with, without) in recorded.blocks.iter().zip(&plain.blocks) {
            let info = with.info.as_ref().expect("asked for");
            // five channels and the LFE
            assert_eq!(with.coeffs.len(), 6);
            assert_eq!(info.exps.len(), 6);
            assert_eq!(info.bap.len(), 6);
            assert_eq!(info.endmant.len(), 5);
            assert!(with.coeffs == without.coeffs);
            assert_eq!(with.blksw, without.blksw);
        }
    }

    /// The committed E-AC-3 fixture: 63 frames of 1 792 bytes, each with a
    /// JOC payload of clip gain 1.
    fn fixture_bytes() -> Vec<u8> {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../oadec-cli/tests/fixtures/authored-scene.ec3"
        );
        std::fs::read(path).expect("the fixture")
    }

    /// A copy of the fixture whose JOC payloads say a clip gain of 1.5 from
    /// frame `from` on: `joc_clipgain_y`, five bits, fifteen bits into the
    /// payload. The frame checks are repaired.
    fn two_clip_gains(from: usize) -> Vec<u8> {
        let mut stream = fixture_bytes();
        let mut noise = oadec_eac3::Noise::default();
        let quiet = Options {
            dither: false,
            ..Options::default()
        };
        for (n, frame) in stream.as_chunks_mut::<1792>().0.iter_mut().enumerate() {
            let parsed = oadec_eac3::Frame::parse(frame, &mut noise, quiet).expect("a frame");
            if n >= from {
                let at = joc_payload_bit(&parsed).expect("a JOC payload");
                put_bits(frame, at + 15, 5, 16);
                oadec_eac3::repair::fix_crcs(frame);
            }
        }
        stream
    }

    /// `verify` reads what a stream says and does not listen to it: its
    /// report has no figure of the samples, and it makes the samples of no
    /// frame. Asked to decode, it makes them all.
    #[test]
    fn verify_makes_no_samples_where_its_report_has_no_figure_of_them() {
        let source = Source::memory("the fixture", fixture_bytes());
        let read = report(&source).expect("a report");
        assert_eq!(read.pass.frames, 63);
        assert_eq!(read.pass.heard, 0);
        assert!(read.pass.core_peak.is_empty());
        let decoded = report_with(
            &source,
            &ReportOptions {
                decode: true,
                ..ReportOptions::default()
            },
        )
        .expect("a report");
        assert_eq!(decoded.pass.frames, 63);
        assert_eq!(decoded.pass.heard, 63);
        // and `verify --decode` is what asks
        for (decode, heard) in [(false, 0), (true, 63)] {
            let asked = crate::api::VerifyOptions {
                decode,
                ..crate::api::VerifyOptions::default()
            };
            let crate::api::Verified::Ac3(read) =
                crate::api::verify(&source, &asked).expect("a report")
            else {
                panic!("the fixture is an E-AC-3 stream");
            };
            assert_eq!(read.pass.heard, heard, "decode {decode}");
        }
    }

    /// The level of the core under each clip gain is a figure of the
    /// samples, and a report has it where the samples are made. A stream
    /// whose payloads carry a second clip gain is read as every other stream
    /// is, once and without listening, wherever the second clip gain shows:
    /// in the second frame, in the middle, or in the last frame. Asked to
    /// decode, the report has the figure every frame decoded gives.
    #[test]
    fn a_second_clip_gain_does_not_make_verify_listen() {
        for from in [1, 30, 62] {
            let source = Source::memory("two clip gains", two_clip_gains(from));
            let read = report(&source).expect("a report");
            assert_eq!(read.pass.frames, 63, "from frame {from}");
            assert_eq!(read.pass.heard, 0, "from frame {from}");
            assert!(read.pass.core_peak.is_empty(), "from frame {from}");
            let decoded = report_with(
                &source,
                &ReportOptions {
                    decode: true,
                    ..ReportOptions::default()
                },
            )
            .expect("a report");
            assert_eq!(decoded.pass.heard, 63, "from frame {from}");
            let (whole, _, _) = pass_listing(
                &source,
                Options::default(),
                ProgramConfig::default(),
                oadec_eac3::OnCrcError::Decode,
                &|_| true,
                Diag::DEFAULT_MAX_PER_RULE,
                |_| Ok(()),
            )
            .expect("a pass");
            assert_eq!(whole.heard, 63);
            assert_eq!(decoded.pass.core_peak, whole.core_peak, "from frame {from}");
            let frames: Vec<u64> = decoded
                .pass
                .core_peak
                .values()
                .map(|level| level.2)
                .collect();
            assert_eq!(frames, [from as u64, 63 - from as u64], "from frame {from}");
            assert!(decoded.pass.core_peak.values().all(|level| level.0 > 0.0));
        }
    }

    /// The check that runs beside `emdf` and `oamd` prints nothing. It makes
    /// the samples of no frame, whatever the clip gains, and reads the stream
    /// once.
    #[test]
    fn the_check_beside_another_command_makes_no_samples() {
        for stream in [fixture_bytes(), two_clip_gains(30)] {
            let source = Source::memory("a stream", stream);
            let (p, sync_errors, skipped) = check_pass(&source, &|| true).expect("a pass");
            assert_eq!((p.frames, sync_errors, skipped), (63, 0, 0));
            assert_eq!(p.heard, 0);
            assert!(p.core_peak.is_empty());
        }
    }

    /// The first frame group of the committed E-AC-3 fixture, decoded.
    fn first_group() -> ProgramFrame {
        first_groups(1).remove(0)
    }

    /// The first `n` frame groups of the committed E-AC-3 fixture, decoded.
    fn first_groups(n: usize) -> Vec<ProgramFrame> {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../oadec-cli/tests/fixtures/authored-scene.ec3"
        );
        let stream = std::fs::read(path).expect("the fixture");
        let mut dec = ProgramDecoder::new(Options::default());
        let mut groups = Vec::new();
        let mut at = 0;
        while groups.len() < n {
            let header = FrameHeader::parse(&stream[at..]).expect("a syncframe");
            dec.push(&stream[at..at + header.frame_bytes], &header)
                .expect("a frame that decodes");
            if let Some(frame) = dec.pop() {
                groups.push(frame);
            }
            at += header.frame_bytes;
        }
        groups
    }

    /// The rules that fired, with how often. Each finding of these tests is
    /// one event, so a rule weighs as much as it counts.
    fn fired(diag: &Diag) -> Vec<(RuleId, u64)> {
        diag.iter()
            .map(|(rule, t)| {
                assert_eq!(t.magnitude, t.count, "{rule:?}");
                (rule, t.count)
            })
            .collect()
    }

    /// What assembling a programme counts is filed under the rule each
    /// counter is, where the frame that raised it is, and once: a counter
    /// that has not moved since it was last looked at files nothing.
    #[test]
    fn what_the_programme_counts_is_filed_under_its_rule_where_it_was_counted() {
        type Raise = fn(&mut oadec_eac3::ProgramStats);
        let counters: [(RuleId, Raise); 9] = [
            (RuleId::ProgramDependentDropped, |s| {
                s.dependent_dropped += 2
            }),
            (RuleId::ProgramOrphanDependent, |s| s.orphan_dependents += 2),
            (RuleId::ProgramMisaligned, |s| s.misaligned += 2),
            (RuleId::ProgramLocation, |s| s.location_errors += 2),
            (RuleId::ProgramOverCapacity, |s| s.over_capacity += 2),
            (RuleId::ProgramLayoutChange, |s| s.layout_changes += 2),
            (RuleId::ProgramDuplicateFrame, |s| {
                s.duplicate_substream_frames += 2
            }),
            (RuleId::ProgramStalledSubstream, |s| {
                s.stalled_substreams += 2
            }),
            (RuleId::ProgramMissingFrame, |s| {
                s.missing_substream_frames += 2
            }),
        ];
        for (rule, raise) in counters {
            let mut stats = oadec_eac3::ProgramStats::default();
            let mut seen = ProgramSeen::default();
            let mut diag = Diag::default();
            seen.file(&stats, Location::byte(0), &mut diag);
            assert!(diag.is_empty(), "{rule:?}: nothing was counted yet");
            raise(&mut stats);
            seen.file(&stats, Location::byte(4096), &mut diag);
            assert_eq!(fired(&diag), [(rule, 2)], "{rule:?}");
            assert_eq!(diag.get(rule).unwrap().first.at, Location::byte(4096));
            // looked at again, the same count is no new finding
            seen.file(&stats, Location::byte(8192), &mut diag);
            assert_eq!(fired(&diag), [(rule, 2)], "{rule:?}");
            raise(&mut stats);
            seen.file(&stats, Location::byte(8192), &mut diag);
            assert_eq!(fired(&diag), [(rule, 4)], "{rule:?}");
            assert_eq!(diag.get(rule).unwrap().last, Location::byte(8192));
        }

        // A frame that would not decode: of the independent substream it is
        // what stops a decode, of a dependent one it is that substream's.
        let mut stats = oadec_eac3::ProgramStats::default();
        let mut seen = ProgramSeen::default();
        let mut diag = Diag::default();
        stats.decode_errors.insert((0, 0), 1);
        stats.decode_errors.insert((1, 3), 2);
        seen.file(&stats, Location::byte(64), &mut diag);
        assert_eq!(
            fired(&diag),
            [(RuleId::FrameDecode, 1), (RuleId::SubstreamDecode, 2)]
        );
        assert_eq!(
            diag.get(RuleId::FrameDecode).unwrap().first.at,
            Location::byte(64)
        );
        assert_eq!(
            diag.get(RuleId::SubstreamDecode).unwrap().first.at,
            Location::byte(64).in_substream(3)
        );
        seen.file(&stats, Location::byte(128), &mut diag);
        assert_eq!(
            fired(&diag),
            [(RuleId::FrameDecode, 1), (RuleId::SubstreamDecode, 2)]
        );
    }

    /// A rule and its counter are one fact told twice. Each of the 26 rules
    /// is held to the counter it is counted under: a counter raised without
    /// its finding is a disagreement, and so is a finding without its
    /// counter, and with both there is none.
    #[test]
    fn every_rule_is_held_to_its_counter() {
        type Raise = fn(&mut Pass);
        let table: [(RuleId, Raise); 63] = [
            (RuleId::FrameDecode, |p| p.decode_errors += 1),
            (RuleId::FrameCrc, |p| p.crc_failures += 1),
            (RuleId::FrameTailOverrun, |p| p.tail_overruns += 1),
            (RuleId::SubstreamDecode, |p| {
                p.subs.entry((1, 0)).or_default().decode_errors += 1
            }),
            (RuleId::SubstreamCrc, |p| {
                p.subs.entry((1, 0)).or_default().crc_failures += 1
            }),
            (RuleId::SubstreamTailOverrun, |p| {
                p.subs.entry((1, 0)).or_default().tail_overruns += 1
            }),
            (RuleId::ProgramDependentDropped, |p| {
                p.program.dependent_dropped += 1
            }),
            (RuleId::ProgramOrphanDependent, |p| {
                p.program.orphan_dependents += 1
            }),
            (RuleId::ProgramMisaligned, |p| p.program.misaligned += 1),
            (RuleId::ProgramLocation, |p| p.program.location_errors += 1),
            (RuleId::ProgramOverCapacity, |p| {
                p.program.over_capacity += 1
            }),
            (RuleId::ProgramLayoutChange, |p| {
                p.program.layout_changes += 1
            }),
            (RuleId::ProgramRateChange, |p| p.rates.changes += 1),
            (RuleId::ProgramDuplicateFrame, |p| {
                p.program.duplicate_substream_frames += 1
            }),
            (RuleId::ProgramStalledSubstream, |p| {
                p.program.stalled_substreams += 1
            }),
            (RuleId::ProgramMissingFrame, |p| {
                p.program.missing_substream_frames += 1
            }),
            (RuleId::ProgramSilenceLeftOut, |p| {
                p.program.silence_left_out += 1
            }),
            (RuleId::EmdfMissingContainer, |p| {
                p.emdf.containers = 1;
                p.emdf.container_errors += 1
            }),
            (RuleId::EmdfPayloadConfig, |p| {
                p.emdf.payload_config_violations += 1
            }),
            (RuleId::BsiComplexityIndex, |p| p.complexity_mismatches += 1),
            (RuleId::OamdParse, |p| p.emdf.oamd_errors += 1),
            (RuleId::OamdUnusable, |p| p.emdf.oamd_unusable += 1),
            (RuleId::OamdStaleSize, |p| p.emdf.oamd_stale_sizes += 1),
            (RuleId::OamdVersion, |p| p.emdf.oamd_other_versions += 1),
            (RuleId::OamdReservedValue, |p| {
                p.emdf.oamd_reserved_values += 1
            }),
            (RuleId::OamdUnknownElement, |p| {
                p.emdf.oamd_unknown_elements += 1
            }),
            (RuleId::OamdUnreadElement, |p| {
                p.emdf.oamd_unread_elements += 1
            }),
            (RuleId::OamdPadding, |p| p.emdf.oamd_padding += 1),
            (RuleId::JocParse, |p| p.emdf.joc_errors += 1),
            (RuleId::JocReservedExtConfig, |p| {
                p.emdf.joc_reserved_ext += 1
            }),
            (RuleId::JocSizeMismatch, |p| p.emdf.joc_size_mismatch += 1),
            (RuleId::EmdfSyntaxVersion, |p| {
                *p.emdf.protection.versions.entry(1).or_default() += 1
            }),
            (RuleId::EmdfProtectionReserved, |p| {
                p.emdf.protection.reserved_primary_code += 1
            }),
            (RuleId::EmdfProtectionChanged, |p| {
                p.emdf.protection.changes += 1
            }),
            (RuleId::EmdfDurationGroups, |p| {
                p.emdf.duration_groups_over += 1
            }),
            (RuleId::EmdfReservedBit, |p| p.emdf.reserved_bits += 1),
            (RuleId::EmdfContainerPadding, |p| p.emdf.fill_nonzero += 1),
            (RuleId::EmdfPayloadUnknown, |p| p.emdf.payloads_unknown += 1),
            (RuleId::EmdfPayloadUnparsed, |p| {
                p.emdf.payloads_unparsed += 1
            }),
            (RuleId::EmdfProtectionTruncated, |p| {
                p.emdf.protection_truncated += 1
            }),
            (RuleId::JocSequenceRestart, |p| p.emdf.joc_seq_restarts += 1),
            (RuleId::JocSequenceGap, |p| p.emdf.joc_seq_gaps += 1),
            (RuleId::JocMissingPayload, |p| p.emdf.joc_missing += 1),
            (RuleId::JocProgramChange, |p| p.emdf.joc_changes += 1),
            (RuleId::JocUndeclared, |p| p.emdf.joc_undeclared += 1),
            (RuleId::EmdfBrokenContainer, |p| {
                p.emdf.broken_containers += 1
            }),
            (RuleId::AudblkExponentReuse, |p| {
                *p.breaches.entry(RuleId::AudblkExponentReuse).or_default() += 1
            }),
            (RuleId::AudblkParameterReuse, |p| {
                *p.breaches.entry(RuleId::AudblkParameterReuse).or_default() += 1
            }),
            (RuleId::AudblkReuseAfterChange, |p| {
                *p.breaches
                    .entry(RuleId::AudblkReuseAfterChange)
                    .or_default() += 1
            }),
            (RuleId::AudblkCouplingChannels, |p| {
                *p.breaches
                    .entry(RuleId::AudblkCouplingChannels)
                    .or_default() += 1
            }),
            (RuleId::AudblkSpxRegion, |p| {
                *p.breaches.entry(RuleId::AudblkSpxRegion).or_default() += 1
            }),
            (RuleId::AudblkDeltaReserved, |p| {
                *p.breaches.entry(RuleId::AudblkDeltaReserved).or_default() += 1
            }),
            (RuleId::AudblkDeltaRange, |p| {
                *p.breaches.entry(RuleId::AudblkDeltaRange).or_default() += 1
            }),
            (RuleId::BsiDialnormReserved, |p| {
                *p.breaches.entry(RuleId::BsiDialnormReserved).or_default() += 1
            }),
            (RuleId::AudfrmUnusedFlag, |p| {
                *p.breaches.entry(RuleId::AudfrmUnusedFlag).or_default() += 1
            }),
            (RuleId::FrameFiveEighths, |p| {
                *p.breaches.entry(RuleId::FrameFiveEighths).or_default() += 1
            }),
            (RuleId::SubstreamOrder, |p| p.order.out_of_order += 1),
            (RuleId::SubstreamAlignment, |p| p.order.misaligned += 1),
            (RuleId::EmdfPayloadFrequency, |p| {
                p.emdf.payload_repeats += 1
            }),
            (RuleId::DiscBdPrimary, |p| p.disc.misses += 1),
            (RuleId::DiscBdSecondary, |p| {
                p.profile.misses[Profile::BdSecondary as usize] += 1;
            }),
            (RuleId::ProfileAtsc, |p| {
                p.profile.misses[Profile::Atsc as usize] += 1
            }),
            (RuleId::ProfileCmaf, |p| {
                p.profile.misses[Profile::Cmaf as usize] += 1
            }),
        ];
        assert_eq!(disagreement(&Pass::default(), 0, 0), None);
        let mut held = vec![RuleId::FrameSync, RuleId::FrameSkipped];
        for (rule, raise) in table {
            let mut pass = Pass::default();
            raise(&mut pass);
            let said = disagreement(&pass, 0, 0).expect("a counter without its finding");
            assert!(said.starts_with(rule.info().id), "{rule:?}: {said}");
            pass.diag.add(rule, Location::default(), 1, String::new);
            assert_eq!(disagreement(&pass, 0, 0), None, "{rule:?}");
            // a finding more than the counter counted
            pass.diag.add(rule, Location::default(), 1, String::new);
            assert!(disagreement(&pass, 0, 0).is_some(), "{rule:?}");
            held.push(rule);
        }
        // the two the walk over the bytes counts, the second by its bytes
        let mut pass = Pass::default();
        assert!(disagreement(&pass, 1, 0).unwrap().starts_with("frame.sync"));
        pass.diag
            .add(RuleId::FrameSync, Location::byte(0), 1, String::new);
        assert_eq!(disagreement(&pass, 1, 0), None);
        assert!(
            disagreement(&pass, 1, 7)
                .unwrap()
                .starts_with("frame.skipped")
        );
        pass.diag
            .add(RuleId::FrameSkipped, Location::byte(0), 7, String::new);
        assert_eq!(disagreement(&pass, 1, 7), None);
        // and that was every rule of the catalog
        held.sort();
        assert_eq!(held, RuleId::ALL);
        // a rule that fails no stream leaves the verdict alone, and the
        // counters agree: a warning is no disagreement
        let mut pass = Pass::default();
        pass.emdf.oamd_stale_sizes = 1;
        pass.diag
            .add(RuleId::OamdStaleSize, Location::default(), 1, String::new);
        assert!(is_clean(&pass, 0, 0) && pass.diag.passes(Severity::Error));
        assert_eq!(disagreement(&pass, 0, 0), None);
    }

    /// What a frame group shows of its frames is filed at that group: a CRC
    /// that does not hold and blocks that end inside the tail, of the
    /// independent substream and of a dependent one, which is told apart by
    /// its substream.
    #[test]
    fn a_frame_and_a_dependent_frame_are_filed_at_their_group() {
        let mut frame = first_group();
        let index = frame.index;
        let mut pass = Pass::default();
        let mut diag = Diag::default();
        account(&mut pass, &frame, &mut |_| Ok(()), &mut diag).unwrap();
        assert!(diag.is_empty(), "the fixture is sound: {:?}", fired(&diag));

        frame.parts[0].decoded.crc_ok = false;
        frame.parts[0].decoded.tail_overrun = true;
        let mut pass = Pass::default();
        let mut diag = Diag::default();
        account(&mut pass, &frame, &mut |_| Ok(()), &mut diag).unwrap();
        assert_eq!(
            fired(&diag),
            [(RuleId::FrameCrc, 1), (RuleId::FrameTailOverrun, 1)]
        );
        assert_eq!((pass.crc_failures, pass.tail_overruns), (1, 1));
        for rule in [RuleId::FrameCrc, RuleId::FrameTailOverrun] {
            assert_eq!(diag.get(rule).unwrap().first.at, frame_at(index));
        }

        // the same two of a dependent substream, here substream 2
        let part = oadec_eac3::Part {
            key: (1, 2),
            locations: Vec::new(),
            lfe_implied: false,
            decoded: frame.parts[0].decoded.clone(),
        };
        let mut sub = SubStats::default();
        let mut diag = Diag::default();
        account_sub(&mut sub, 41, &part, &mut diag);
        assert_eq!(
            fired(&diag),
            [(RuleId::SubstreamCrc, 1), (RuleId::SubstreamTailOverrun, 1)]
        );
        assert_eq!((sub.crc_failures, sub.tail_overruns), (1, 1));
        for rule in [RuleId::SubstreamCrc, RuleId::SubstreamTailOverrun] {
            assert_eq!(
                diag.get(rule).unwrap().first.at,
                frame_at(41).in_substream(2)
            );
        }
    }

    /// A frame without a container is filed where the stream carries EMDF,
    /// and nowhere else: skip fields may hold other things, and two AC-3
    /// clips of the corpus fill theirs in some 1 100 frames without one
    /// container.
    #[test]
    fn a_frame_without_a_container_is_filed_only_where_the_stream_carries_emdf() {
        let mut stats = EmdfStats::default();
        stats.scan(3, &[vec![0u8; 16]], false, &mut Diag::default());
        stats.scan(9, &[vec![0u8; 16]], false, &mut Diag::default());
        assert_eq!(stats.missing_frames(), [3, 9]);
        assert_eq!((stats.container_errors, stats.missing_containers()), (2, 0));
        let mut diag = Diag::default();
        stats.file_missing(&mut diag);
        assert!(
            diag.is_empty(),
            "the stream carries no EMDF: {:?}",
            fired(&diag)
        );

        // one container that opens anywhere in the stream, and they are faults
        stats.containers = 1;
        assert_eq!(stats.missing_containers(), 2);
        stats.file_missing(&mut diag);
        assert_eq!(fired(&diag), [(RuleId::EmdfMissingContainer, 2)]);
        let filed = diag.get(RuleId::EmdfMissingContainer).unwrap();
        assert_eq!((filed.first.at, filed.last), (frame_at(3), frame_at(9)));

        // and so they are where the substream declares the extension and not
        // one container opens
        let mut declared = EmdfStats::default();
        declared.scan(4, &[], true, &mut Diag::default());
        declared.declares_joc = true;
        let mut diag = Diag::default();
        declared.file_missing(&mut diag);
        assert_eq!(fired(&diag), [(RuleId::EmdfMissingContainer, 1)]);
    }

    /// What a container declares of itself is counted and filed at its frame,
    /// and fails nothing: a syntax version other than 0, the reserved code
    /// for the length of its primary word, and a key identifier or a length
    /// of a word that the container before did not declare. No stream of the
    /// tests has any of the three, so the containers are written by hand,
    /// without a payload and with words of zeroes, which are never read.
    #[test]
    fn what_a_container_declares_of_itself_is_filed_at_its_frame() {
        use crate::protection::bare_container;
        let mut stats = EmdfStats::default();
        let mut diag = Diag::default();
        let mut scan = |frame: u64, version, key, primary, secondary| {
            stats.scan(
                frame,
                &[bare_container(version, key, primary, secondary)],
                false,
                &mut diag,
            );
        };
        // one key and one length throughout: nothing to say
        scan(0, 0, 0, 1, 0);
        scan(1, 0, 0, 1, 0);
        // another key
        scan(2, 0, 5, 1, 0);
        scan(3, 0, 5, 1, 0);
        // another version, and the first key again
        scan(4, 1, 0, 1, 0);
        // the reserved code, which is another length as well
        scan(5, 0, 0, 0, 0);
        assert_eq!(
            fired(&diag),
            [
                (RuleId::EmdfSyntaxVersion, 1),
                (RuleId::EmdfProtectionReserved, 1),
                (RuleId::EmdfProtectionChanged, 3),
            ]
        );
        let at = |rule| {
            let filed = diag.get(rule).unwrap();
            (filed.first.at, filed.last)
        };
        assert_eq!(at(RuleId::EmdfSyntaxVersion), (frame_at(4), frame_at(4)));
        assert_eq!(
            at(RuleId::EmdfProtectionReserved),
            (frame_at(5), frame_at(5))
        );
        assert_eq!(
            at(RuleId::EmdfProtectionChanged),
            (frame_at(2), frame_at(5))
        );
        let p = &stats.protection;
        assert_eq!(
            (
                p.containers,
                p.other_versions(),
                p.reserved_primary_code,
                p.changes
            ),
            (6, 1, 1, 3)
        );
        assert_eq!(stats.containers, 6);
        // counted, and no fault: each is information
        assert!(diag.passes(Severity::Warning) && !diag.passes(Severity::Info));
        let mut pass = Pass {
            emdf: stats,
            diag,
            ..Pass::default()
        };
        assert!(is_clean(&pass, 0, 0));
        assert_eq!(disagreement(&pass, 0, 0), None);
        // a container the findings do not know of is a disagreement
        pass.emdf.protection.changes += 1;
        assert!(
            disagreement(&pass, 0, 0)
                .unwrap()
                .starts_with("emdf.protection_changed")
        );
    }

    /// The sequence counter of the JOC payloads is followed from one payload
    /// to the next (TS 103 420 clause 6.3.3.3). A counter of 0 after the
    /// first payload is the first frame after a splice; one that is neither
    /// 0 nor the one after the counter before it says that frames are
    /// missing, repeated or out of order. Both are counted and filed at the
    /// frame, and fail nothing. The payloads are those of the fixture, put
    /// to the pass in another order than the stream has them.
    #[test]
    fn the_joc_sequence_counter_is_followed_from_payload_to_payload() {
        let groups = first_groups(4);
        let fields = |i: usize| &groups[i].metadata_part().decoded.skip_fields;
        // in the order of the stream there is nothing to file, and the
        // stream starts where a bitstream starts
        let mut stats = EmdfStats::default();
        let mut diag = Diag::default();
        for i in 0..4 {
            stats.scan(i as u64, fields(i), true, &mut diag);
        }
        assert!(diag.is_empty(), "{:?}", fired(&diag));
        assert_eq!(
            (
                stats.joc_seq_first,
                stats.joc_seq_last,
                stats.joc_seq_restarts,
                stats.joc_seq_gaps
            ),
            (Some(0), Some(3), 0, 0)
        );

        // a stream cut out of the middle of another starts where it was
        // cut, and there is nothing to file in that
        let mut cut = EmdfStats::default();
        let mut none = Diag::default();
        cut.scan(0, fields(2), true, &mut none);
        cut.scan(1, fields(3), true, &mut none);
        assert!(none.is_empty(), "{:?}", fired(&none));
        assert_eq!(
            (
                cut.joc_seq_first,
                cut.joc_seq_last,
                cut.joc_seq_restarts,
                cut.joc_seq_gaps
            ),
            (Some(2), Some(3), 0, 0)
        );

        // the stream again behind itself: a splice
        stats.scan(4, fields(0), true, &mut diag);
        // 2 after 0: one frame is missing
        stats.scan(5, fields(2), true, &mut diag);
        // 2 after 2: a frame twice
        stats.scan(6, fields(2), true, &mut diag);
        // 3 after 2 follows
        stats.scan(7, fields(3), true, &mut diag);
        // 1 after 3: out of order
        stats.scan(8, fields(1), true, &mut diag);
        assert_eq!(
            fired(&diag),
            [(RuleId::JocSequenceRestart, 1), (RuleId::JocSequenceGap, 3)]
        );
        let restart = diag.get(RuleId::JocSequenceRestart).unwrap();
        assert_eq!((restart.first.at, restart.last), (frame_at(4), frame_at(4)));
        let gap = diag.get(RuleId::JocSequenceGap).unwrap();
        assert_eq!((gap.first.at, gap.last), (frame_at(5), frame_at(8)));
        assert_eq!(
            (
                stats.joc_seq_first,
                stats.joc_seq_last,
                stats.joc_seq_restarts,
                stats.joc_seq_gaps,
                stats.joc_seq_zero
            ),
            (Some(0), Some(1), 1, 3, 2)
        );
        assert!(diag.passes(Severity::Warning) && !diag.passes(Severity::Info));
        let pass = Pass {
            emdf: stats,
            diag,
            ..Pass::default()
        };
        assert_eq!(disagreement(&pass, 0, 0), None);
    }

    /// An element of an Object Audio Metadata payload whose declared size is
    /// not its own is counted and fails nothing. No stream of the tests has
    /// one, so one is made: the bits of the first frame's skip fields are
    /// changed one at a time until a payload parses with such an element and
    /// nothing else wrong.
    #[test]
    fn a_stale_element_size_is_a_warning_filed_at_its_frame() {
        let frame = first_group();
        let fields = &frame.metadata_part().decoded.skip_fields;
        let mut sound = EmdfStats::default();
        let mut diag = Diag::default();
        sound.scan(5, fields, true, &mut diag);
        assert!(
            diag.is_empty() && sound.oamd_ok == 1,
            "the fixture is sound"
        );

        let bits: usize = fields.iter().map(|f| f.len() * 8).sum();
        let mut made = 0;
        for bit in 0..bits {
            let mut changed = fields.clone();
            let mut at = bit;
            for field in &mut changed {
                if at < field.len() * 8 {
                    field[at / 8] ^= 0x80 >> (at % 8);
                    break;
                }
                at -= field.len() * 8;
            }
            let mut stats = EmdfStats::default();
            let mut diag = Diag::default();
            stats.scan(5, &changed, true, &mut diag);
            if stats.oamd_stale_sizes == 0 {
                continue;
            }
            // whatever else the change did, the rule fired as often as the
            // counter counted, at the frame
            let filed = diag.get(RuleId::OamdStaleSize).expect("the rule");
            assert_eq!(filed.count, stats.oamd_stale_sizes, "bit {bit}");
            assert_eq!(filed.magnitude, stats.oamd_stale_sizes, "bit {bit}");
            assert_eq!(filed.first.at, frame_at(5));
            if fired(&diag).len() == 1 {
                // and alone it fails nothing
                assert!(diag.passes(Severity::Error) && !diag.passes(Severity::Warning));
                made += 1;
            }
        }
        assert!(
            made > 0,
            "no bit of the skip fields makes a stale size alone"
        );
    }

    /// The skip fields of `fields` with the bits `bits` flipped.
    fn flipped(fields: &[Vec<u8>], bits: &[usize]) -> Vec<Vec<u8>> {
        let mut changed = fields.to_vec();
        for &bit in bits {
            let mut at = bit;
            for field in &mut changed {
                if at < field.len() * 8 {
                    field[at / 8] ^= 0x80 >> (at % 8);
                    break;
                }
                at -= field.len() * 8;
            }
        }
        changed
    }

    /// A payload of another OAMD syntax version is read with version 0's,
    /// and `oamd.version` says so: a warning, filed at its frame, as often as
    /// its counter counts, failing nothing. The fixture's payload is version
    /// 0; one bit of the skip fields makes it another, and nothing else.
    #[test]
    fn another_oamd_version_is_a_warning_filed_at_its_frame() {
        let frame = first_group();
        let fields = &frame.metadata_part().decoded.skip_fields;
        let mut sound = EmdfStats::default();
        let mut diag = Diag::default();
        sound.scan(5, fields, true, &mut diag);
        assert!(diag.get(RuleId::OamdVersion).is_none(), "a clean payload");
        assert_eq!(sound.oamd_other_versions, 0);

        let bits: usize = fields.iter().map(|f| f.len() * 8).sum();
        let mut made = 0;
        for bit in 0..bits {
            let mut stats = EmdfStats::default();
            let mut diag = Diag::default();
            stats.scan(5, &flipped(fields, &[bit]), true, &mut diag);
            if stats.oamd_other_versions == 0 {
                continue;
            }
            let filed = diag.get(RuleId::OamdVersion).expect("the rule");
            assert_eq!(filed.count, stats.oamd_other_versions, "bit {bit}");
            assert_eq!(filed.first.at, frame_at(5));
            if fired(&diag) == [(RuleId::OamdVersion, 1)] {
                // a warning: it fails a stream only when asked to
                assert!(diag.passes(Severity::Error) && !diag.passes(Severity::Warning));
                let pass = Pass {
                    emdf: stats,
                    diag,
                    ..Pass::default()
                };
                assert_eq!(disagreement(&pass, 0, 0), None);
                assert!(is_clean(&pass, 0, 0), "a warning leaves the verdict");
                assert!(verdict(&pass, 0, 0, Severity::Error));
                assert!(
                    !verdict(&pass, 0, 0, Severity::Warning),
                    "--fail-on warning"
                );
                assert!(!verdict(&pass, 0, 0, Severity::Info), "--fail-on info");
                made += 1;
            }
        }
        assert!(made > 0, "no bit makes another version alone");
    }

    /// `object_size_idx` 3 is read on as no size, and `oamd.reserved_value`
    /// says so: a warning, failing nothing by default. The fixture codes size index 0
    /// in its updates; two neighbouring bits of the skip fields make one of
    /// them 3, which reads as many bits as 0 does.
    #[test]
    fn a_reserved_size_is_a_warning_filed_at_its_frame() {
        let frame = first_group();
        let fields = &frame.metadata_part().decoded.skip_fields;
        let mut sound = EmdfStats::default();
        let mut diag = Diag::default();
        sound.scan(5, fields, true, &mut diag);
        assert!(
            diag.get(RuleId::OamdReservedValue).is_none(),
            "a clean payload"
        );
        assert_eq!(sound.oamd_reserved_values, 0);

        let bits: usize = fields.iter().map(|f| f.len() * 8).sum();
        let mut made = 0;
        for bit in 0..bits - 1 {
            let mut stats = EmdfStats::default();
            let mut diag = Diag::default();
            stats.scan(5, &flipped(fields, &[bit, bit + 1]), true, &mut diag);
            if stats.oamd_reserved_values == 0 {
                continue;
            }
            let filed = diag.get(RuleId::OamdReservedValue).expect("the rule");
            assert_eq!(filed.count, stats.oamd_reserved_values, "bit {bit}");
            assert_eq!(filed.first.at, frame_at(5));
            if fired(&diag) == [(RuleId::OamdReservedValue, 1)] {
                assert!(diag.passes(Severity::Error) && !diag.passes(Severity::Warning));
                let pass = Pass {
                    emdf: stats,
                    diag,
                    ..Pass::default()
                };
                assert_eq!(disagreement(&pass, 0, 0), None);
                assert!(is_clean(&pass, 0, 0), "a warning leaves the verdict");
                assert!(verdict(&pass, 0, 0, Severity::Error));
                assert!(
                    !verdict(&pass, 0, 0, Severity::Warning),
                    "--fail-on warning"
                );
                assert!(!verdict(&pass, 0, 0, Severity::Info), "--fail-on info");
                made += 1;
            }
        }
        assert!(made > 0, "no pair of bits makes a reserved size alone");
    }

    /// Bit offset in the frame of the first field of its Object Audio
    /// Metadata payload, and the payload's bytes, if it carries one.
    fn oamd_payload_of(frame: &oadec_eac3::Frame) -> Option<(usize, Vec<u8>)> {
        for (skip, &skip_bit) in frame.skip_fields.iter().zip(&frame.skip_bits) {
            for (i, candidate) in oadec_emdf::container::candidates(skip) {
                let Ok((c, _)) = candidate else { continue };
                for p in &c.payloads {
                    if p.id == PAYLOAD_ID_OAMD {
                        return Some((skip_bit + 8 * i + p.data_bit, p.data.clone()));
                    }
                }
            }
        }
        None
    }

    /// The fixture with the Object Audio Metadata payload of frame `n`
    /// changed: `change` is given the payload's bytes and says which bits of
    /// it to write (offset, width, value). The frame checks are repaired.
    fn fixture_with_oamd(n: usize, change: impl Fn(&[u8]) -> (usize, u32, u32)) -> Vec<u8> {
        let mut stream = fixture_bytes();
        let mut noise = oadec_eac3::Noise::default();
        let quiet = Options {
            dither: false,
            ..Options::default()
        };
        let frame = &mut stream.as_chunks_mut::<1792>().0[n];
        let parsed = oadec_eac3::Frame::parse(frame, &mut noise, quiet).expect("a frame");
        let (at, data) = oamd_payload_of(&parsed).expect("an OAMD payload");
        let (bit, width, value) = change(&data);
        put_bits(frame, at + bit, width, value);
        oadec_eac3::repair::fix_crcs(frame);
        stream
    }

    /// Where in `payload` two neighbouring zero bits, made `11`, give an
    /// `object_size_idx` of 3 and change nothing else that a check sees: the
    /// payload parses, every element keeps its size, the version stays 0.
    fn a_size_index_made_reserved(payload: &[u8]) -> (usize, u32, u32) {
        let bit = |d: &[u8], k: usize| d[k / 8] >> (7 - k % 8) & 1;
        for k in 0..payload.len() * 8 - 1 {
            if bit(payload, k) != 0 || bit(payload, k + 1) != 0 {
                continue;
            }
            let mut d = payload.to_vec();
            d[k / 8] |= 0x80 >> (k % 8);
            d[(k + 1) / 8] |= 0x80 >> ((k + 1) % 8);
            let Ok(o) = Oamd::parse(&d) else { continue };
            let r = o.reserved_values();
            if r.sizes > 0
                && r.divergences == 0
                && o.version_is_known()
                && o.object_element().is_some()
                && o.elements.iter().all(|e| e.size_ok && e.padding_zero)
            {
                return (k, 2, 0b11);
            }
        }
        panic!("no size index of the payload can be made reserved alone")
    }

    /// Where in `payload` the `sample_offset_code` of its object element is,
    /// made the reserved 3 (TS 103 420 clause 5.5.6), which the parser
    /// refuses: the first two bits, coded `00` as the parsed timing says, whose
    /// change to `11` makes the payload fail with that reason and no other.
    fn a_sample_offset_code_made_reserved(payload: &[u8]) -> (usize, u32, u32) {
        let parsed = Oamd::parse(payload).expect("the fixture's payload parses");
        let timing = &parsed.object_element().expect("an object element").timing;
        assert_eq!(
            timing.sample_offset, 0,
            "the fixture codes no sample offset"
        );
        let bit = |k: usize| payload[k / 8] >> (7 - k % 8) & 1;
        for k in 0..payload.len() * 8 - 1 {
            if bit(k) != 0 || bit(k + 1) != 0 {
                continue;
            }
            let mut d = payload.to_vec();
            d[k / 8] |= 0x80 >> (k % 8);
            d[(k + 1) / 8] |= 0x80 >> ((k + 1) % 8);
            if let Err(oadec_emdf::oamd::OamdError::Malformed(m)) = Oamd::parse(&d)
                && m == "reserved sample_offset_code"
            {
                return (k, 2, 0b11);
            }
        }
        panic!("no sample_offset_code of the payload can be made reserved")
    }

    /// An Object Audio Metadata payload that will not parse is an error of
    /// weight one, at its frame, counted under `oamd_errors` as often: the
    /// finding and the counter say the same number, and the stream fails at
    /// the default threshold. Frame 5 of the E-AC-3 fixture is made to code
    /// the reserved `sample_offset_code` 3, which the parser still refuses,
    /// its frame checks repaired; the fixture itself has no such payload.
    #[test]
    fn an_oamd_payload_that_will_not_parse_is_an_error_of_its_frame() {
        let (clean, clean_text, clean_json) = verify_at(fixture_bytes(), None);
        assert!(clean && clean_text.contains("Result:            CLEAN"));
        assert!(!clean_text.contains("oamd.parse"));
        assert_eq!(clean_json["failures"]["oamd_errors"], 0);
        assert!(
            clean_json["diagnostics"]["rules"]
                .as_array()
                .expect("rules")
                .iter()
                .all(|r| r["id"] != "oamd.parse")
        );

        let stream = fixture_with_oamd(5, a_sample_offset_code_made_reserved);
        let (clean, text, json) = verify_at(stream, None);

        // the counter: one payload that will not parse
        assert_eq!(json["failures"]["oamd_errors"], 1);
        // the finding: one, of weight one, at frame 5, an error
        let rule = json["diagnostics"]["rules"]
            .as_array()
            .expect("rules")
            .iter()
            .find(|r| r["id"] == "oamd.parse")
            .expect("oamd.parse fired")
            .clone();
        assert_eq!(rule["severity"], "error");
        assert_eq!(rule["count"], 1);
        assert_eq!(
            rule["magnitude"], 1,
            "a payload that will not parse weighs one"
        );
        assert_eq!(rule["legacy_counter"], "oamd_errors");
        assert_eq!(rule["first"]["frame"], 5);
        assert_eq!(rule["last"]["frame"], 5);
        assert_eq!(
            rule["first_message"],
            "malformed OAMD: reserved sample_offset_code"
        );
        // and the two say the same number
        assert_eq!(
            rule["magnitude"], json["failures"]["oamd_errors"],
            "the finding and the counter disagree"
        );
        // nothing else changed: the other rules are the clean fixture's
        let others = |j: &Value| -> Vec<(String, u64)> {
            let mut v: Vec<(String, u64)> = j["diagnostics"]["rules"]
                .as_array()
                .expect("rules")
                .iter()
                .filter(|r| r["id"] != "oamd.parse")
                .map(|r| {
                    (
                        r["id"].as_str().unwrap().to_string(),
                        r["count"].as_u64().unwrap(),
                    )
                })
                .collect();
            v.sort();
            v
        };
        assert_eq!(others(&json), others(&clean_json));
        let listed: Vec<&Value> = json["diagnostics"]["findings"]
            .as_array()
            .expect("findings")
            .iter()
            .filter(|f| f["rule"] == "oamd.parse")
            .collect();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0]["magnitude"], 1);
        assert_eq!(listed[0]["frame"], 5);

        // the text lists it, and the default verdict fails (exit 7)
        let findings: Vec<&str> = text
            .lines()
            .skip_while(|l| !l.starts_with("Findings:"))
            .take_while(|l| !l.starts_with("Rules:"))
            .collect();
        assert!(
            findings
                .iter()
                .any(|l| l.contains("error") && l.contains("oamd.parse") && l.contains("frame 5")),
            "oamd.parse at frame 5 is not listed under Findings:\n{text}"
        );
        assert!(!clean, "a payload that will not parse fails the stream");
        assert!(text.contains("Result:            PROBLEMS"));
    }

    /// `verify` of a stream, at a threshold, the way the command runs it:
    /// whether it is clean (exit 0, else 7), its text and its JSON.
    fn verify_at(stream: Vec<u8>, fail_on: Option<Severity>) -> (bool, String, Value) {
        let source = Source::memory("a stream", stream);
        let verified = crate::api::verify(
            &source,
            &crate::api::VerifyOptions {
                fail_on,
                ..crate::api::VerifyOptions::default()
            },
        )
        .expect("a report");
        let mut text = Vec::new();
        verified
            .print(false, &mut text, &mut Vec::new())
            .expect("the text");
        let json = verified.json().expect("the JSON").expect("a frame decoded");
        (
            verified.clean(),
            String::from_utf8(text).expect("text"),
            json,
        )
    }

    /// The checksum of a dependent frame is reported whether or not its body
    /// decodes, as it is for a frame of the independent substream: a frame
    /// that breaks both rules is found under both, where it is, and one whose
    /// checksum holds only under `substream.decode`.
    #[test]
    fn r18_p1_a_dependent_frame_that_will_not_decode_still_says_its_checksum_fails() {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../oadec-eac3/tests/fixtures/eac3-71-tones.ec3"
        );
        let whole = std::fs::read(path).expect("the fixture");
        let core = FrameHeader::parse(&whole).expect("a core").frame_bytes;
        let header = FrameHeader::parse(&whole[core..]).expect("a dependent frame");
        assert_eq!(header.stream_type, oadec_eac3::StreamType::Dependent);
        let group = core + header.frame_bytes;
        // the dependent frame of the second group
        let at = group + core;
        for (undecodable, failing) in [(true, true), (true, false), (false, true), (false, false)] {
            let what = format!("undecodable {undecodable}, failing {failing}");
            let mut stream = whole[..4 * group].to_vec();
            let frame = &mut stream[at..at + header.frame_bytes];
            if undecodable {
                let end = frame.len() - 2;
                frame[end / 4..end].fill(0xFF);
                oadec_eac3::repair::fix_crcs(frame).expect("a whole syncframe");
            }
            if failing {
                *frame.last_mut().expect("a byte") ^= 1;
            }
            let parsed = oadec_eac3::Frame::inspect(frame, &mut oadec_eac3::Noise::default());
            assert_eq!(parsed.is_err(), undecodable, "{what}");

            let (clean, text, json) = verify_at(stream, None);
            assert_eq!(clean, !undecodable && !failing, "{what}\n{text}");
            let (failures, sub) = (&json["failures"], &json["program"][1]);
            for (total, own, want) in [
                ("substream_decode_errors", "decode_errors", undecodable),
                ("substream_crc_failures", "crc_failures", failing),
            ] {
                assert_eq!(failures[total], u64::from(want), "{what}: {total}");
                assert_eq!(sub[own], u64::from(want), "{what}: {own}");
            }
            assert_eq!(failures["crc_failures"], 0, "{what}: the core is whole");
            let rules = json["diagnostics"]["rules"].as_array().expect("the rules");
            for (id, want) in [
                ("substream.decode", undecodable),
                ("substream.crc", failing),
            ] {
                let rule = rules.iter().find(|r| r["id"] == id);
                assert_eq!(rule.is_some(), want, "{what}: {id}");
                if let Some(rule) = rule.filter(|_| undecodable) {
                    assert_eq!(rule["count"], 1, "{what}: {id}");
                    assert_eq!(rule["first"]["offset"], at, "{what}: {id}");
                    assert_eq!(rule["first"]["substream"], 0, "{what}: {id}");
                }
            }
        }
    }

    /// What an Object Audio Metadata payload is read on past is a warning in
    /// every report `verify` makes of an E-AC-3 stream: listed under
    /// `Findings:` with no threshold given, `"severity": "warning"` in the
    /// JSON, no counter of `failures` moved, the verdict and the `Result:`
    /// line kept at the default threshold, and failed at `--fail-on warning`
    /// and `--fail-on info`. The fixture is clean of both; frame 5 of it is
    /// made to declare version 1, or to code a size index of 3.
    #[test]
    fn an_oamd_payload_read_on_past_is_a_warning_in_every_report() {
        let (clean, clean_text, clean_json) = verify_at(fixture_bytes(), None);
        assert!(clean && clean_text.contains("Result:            CLEAN"));
        let rules = |json: &Value| -> Vec<(String, String, u64)> {
            json["diagnostics"]["rules"]
                .as_array()
                .expect("rules")
                .iter()
                .map(|r| {
                    (
                        r["id"].as_str().unwrap().to_string(),
                        r["severity"].as_str().unwrap().to_string(),
                        r["count"].as_u64().unwrap(),
                    )
                })
                .collect()
        };
        let clean_rules = rules(&clean_json);
        for id in ["oamd.version", "oamd.reserved_value"] {
            assert!(!clean_text.contains(id), "{id} in a clean stream");
            assert!(clean_rules.iter().all(|r| r.0 != id));
        }
        assert!(verify_at(fixture_bytes(), Some(Severity::Warning)).0);

        let cases: [(&str, Vec<u8>); 2] = [
            ("oamd.version", fixture_with_oamd(5, |_| (0, 2, 1))),
            (
                "oamd.reserved_value",
                fixture_with_oamd(5, a_size_index_made_reserved),
            ),
        ];
        for (id, stream) in cases {
            // no threshold given
            let (clean, text, json) = verify_at(stream.clone(), None);
            let findings: Vec<&str> = text
                .lines()
                .skip_while(|l| !l.starts_with("Findings:"))
                .take_while(|l| !l.starts_with("Rules:"))
                .collect();
            assert!(
                findings
                    .iter()
                    .any(|l| l.contains("warning") && l.contains(id)),
                "{id} is not listed under Findings:\n{text}"
            );
            let mut expected = clean_rules.clone();
            expected.push((id.to_string(), "warning".to_string(), 1));
            let mut got = rules(&json);
            got.sort();
            expected.sort();
            assert_eq!(got, expected, "{id}: the rules that fired");
            assert_eq!(json["failures"], clean_json["failures"], "{id}: failures");
            let keys = |v: &Value| {
                v["failures"]
                    .as_object()
                    .expect("failures")
                    .keys()
                    .cloned()
                    .collect::<Vec<_>>()
            };
            assert_eq!(
                keys(&json),
                keys(&clean_json),
                "{id}: the fields of failures"
            );
            assert!(clean, "{id}: the default verdict is kept (exit 0)");
            assert!(text.contains("Result:            CLEAN"), "{id}");

            // asked to fail on warnings, or on information
            for fail_on in [Severity::Warning, Severity::Info] {
                let (clean, text, _) = verify_at(stream.clone(), Some(fail_on));
                assert!(!clean, "{id} at --fail-on {}: exit 7", fail_on.name());
                assert!(text.contains("Result:            PROBLEMS"), "{id}");
            }
        }
    }
}

/// Round 7: what the pass over the skip fields files of a container whose
/// syntax the clause holds tighter than the parser reads it. A finding is
/// looked for by the name of its rule, as the tests were written at stop 1,
/// before the rules were in the catalog.
///
/// Every container is a bit string written out by hand from ETSI TS 102 366
/// V1.4.1, clause H.2.1, field by field; no writer of this repository builds
/// them. Payload ids 1 to 9 and 12 are used where a payload is needed: the
/// pass parses no payload but 11 and 14, so none of them can fail as a
/// payload.
#[cfg(test)]
mod r7_emdf {
    use super::*;

    /// A finding by the name of its rule: the count, and where it was first
    /// and last filed.
    type Found = (&'static str, u64, Location, Location);

    /// The bytes of a bit string written out by hand, most significant bit
    /// first; anything but `0` and `1` is a separator, and the last byte is
    /// filled with zeroes.
    fn bits(s: &str) -> Vec<u8> {
        let mut out = Vec::new();
        for (i, c) in s.chars().filter(|c| matches!(c, '0' | '1')).enumerate() {
            if i % 8 == 0 {
                out.push(0);
            }
            if c == '1' {
                *out.last_mut().unwrap() |= 0x80 >> (i % 8);
            }
        }
        out
    }

    /// A skip field that holds the container `body` behind the sync word
    /// 0x5838 and its 16-bit length (clause H.2.1.1), the length being every
    /// byte of the body.
    fn skip_field(body: &[u8]) -> Vec<u8> {
        let mut out = vec![0x58, 0x38];
        out.extend((body.len() as u16).to_be_bytes());
        out.extend(body);
        out
    }

    /// Scans each body, one frame each from frame 0, and returns the pass
    /// and every finding by its name.
    fn scan(bodies: &[Vec<u8>]) -> (EmdfStats, Vec<Found>) {
        let mut stats = EmdfStats::default();
        let mut diag = Diag::default();
        for (frame, body) in bodies.iter().enumerate() {
            stats.scan(frame as u64, &[skip_field(body)], false, &mut diag);
        }
        stats.file_missing(&mut diag);
        let found = diag
            .iter()
            .map(|(rule, t)| (rule.info().id, t.count, t.first.at, t.last))
            .collect();
        (stats, found)
    }

    /// The count and the first and last frame of the finding named `id`.
    fn filed(found: &[Found], id: &str) -> Option<(u64, Location, Location)> {
        found
            .iter()
            .find(|(name, ..)| *name == id)
            .map(|&(_, count, first, last)| (count, first, last))
    }

    /// Every container opened, and none of the findings is an error.
    fn every_container_opened(stats: &EmdfStats, frames: u64, found: &[Found]) {
        assert_eq!(stats.containers, frames, "{found:?}");
        assert_eq!(
            (stats.container_errors, stats.false_syncs),
            (0, 0),
            "{found:?}"
        );
        for (id, ..) in found {
            let rule = RuleId::from_id(id).expect("a rule of the catalog");
            assert!(
                rule.info().severity < Severity::Error,
                "{id} is an error: {found:?}"
            );
        }
    }

    /// `duration` is `variable_bits(11)` limited to two groups: the
    /// `read_more` bit of the second group shall be 0 (clause H.2.2.3.4).
    /// Frame 0 carries two groups, frame 1 three. The field is read on, so
    /// the container opens and its duration is the value of the three
    /// groups, (((0 + 1) << 11) + 0 + 1) << 11 = 4 196 352; frame 1 is filed
    /// under `emdf.duration_groups`, a warning (plan K6).
    ///
    /// ```text
    /// 00 000 00001             version 0, key_id 0, payload id 1
    /// 0                        smploffste
    /// 1                        duratione
    /// 00000000000 1            duration group 1, read_more 1
    /// 00000000000 0|1          group 2: read_more 0 (frame 0) or 1 (frame 1)
    /// 00000000000 0            group 3 (frame 1 only)
    /// 0 0 1                    groupide, codecdatae, discard_unknown_payload
    /// 00000000 0               payload size 0
    /// 00000                    the end of the payloads
    /// 01 00 01011010           an 8-bit primary word, no secondary
    /// ```
    #[test]
    fn a_duration_of_three_groups_is_named() {
        let two = bits(
            "00 000 00001 0 1 00000000000 1 00000000000 0 0 0 1 00000000 0 00000 01 00 01011010",
        );
        let three = bits(
            "00 000 00001 0 1 00000000000 1 00000000000 1 00000000000 0 \
             0 0 1 00000000 0 00000 01 00 01011010",
        );
        let durations: Vec<_> = [&two, &three]
            .iter()
            .map(|b| {
                container::parse_evolution(b).unwrap().payloads[0]
                    .config
                    .duration
            })
            .collect();
        assert_eq!(durations, [Some(2048), Some(4_196_352)]);
        let (stats, found) = scan(&[two, three]);
        every_container_opened(&stats, 2, &found);
        assert_eq!(
            filed(&found, "emdf.duration_groups"),
            Some((1, frame_at(1), frame_at(1))),
            "{found:?}"
        );
        let rule = RuleId::from_id("emdf.duration_groups").expect("in the catalog");
        assert_eq!(rule.info().severity, Severity::Warning);
    }

    /// `smploffst` is eleven bits and a reserved bit (clause H.2.1.3). The
    /// parser reads the bit and keeps it in `sample_offset_reserved_set`,
    /// and nothing says it was set. Frame 0 leaves it 0, frame 1 sets it:
    /// frame 1 is filed under `emdf.reserved_bit`, information.
    ///
    /// ```text
    /// 00 000 00001             version 0, key_id 0, payload id 1
    /// 1 00000000101 0|1        smploffste, smploffst 5, the reserved bit
    /// 0 0 0 1                  duratione, groupide, codecdatae, discard_unknown_payload
    /// 00000000 0               payload size 0
    /// 00000 01 00 01011010     the end, an 8-bit primary word
    /// ```
    #[test]
    fn the_reserved_bit_after_smploffst_is_reported() {
        let body = |reserved: &str| {
            bits(&format!(
                "00 000 00001 1 00000000101 {reserved} 0 0 0 1 00000000 0 00000 01 00 01011010"
            ))
        };
        let (clear, set) = (body("0"), body("1"));
        let kept: Vec<_> = [&clear, &set]
            .iter()
            .map(|b| {
                let (c, _) = container::parse_emdf_with_sync(&skip_field(b)).unwrap();
                let config = &c.payloads[0].config;
                (config.sample_offset, config.sample_offset_reserved_set)
            })
            .collect();
        assert_eq!(kept, [(Some(5), false), (Some(5), true)]);
        let (stats, found) = scan(&[clear, set]);
        every_container_opened(&stats, 2, &found);
        assert_eq!(
            filed(&found, "emdf.reserved_bit"),
            Some((1, frame_at(1), frame_at(1))),
            "{found:?}"
        );
        let rule = RuleId::from_id("emdf.reserved_bit").expect("in the catalog");
        assert_eq!(rule.info().severity, Severity::Info);
    }

    /// A container that does not end on a byte is filled to the byte its
    /// length names, and the bits of the fill shall be zero (clause
    /// H.2.2.1.2). The container below takes 22 bits, so two bits of fill
    /// close its third byte: 00 in frame 0, 11 in frame 1, which is filed
    /// under `emdf.container_padding`, information. Both open.
    ///
    /// ```text
    /// 00 000 00000             version 0, key_id 0, no payload
    /// 01 00 01011010           an 8-bit primary word, no secondary
    /// 00|11                    the fill to the byte (24 bits)
    /// ```
    #[test]
    fn nonzero_fill_after_a_container_is_reported() {
        let zero = bits("00 000 00000 01 00 01011010 00");
        let ones = bits("00 000 00000 01 00 01011010 11");
        assert_eq!((zero.len(), ones.len()), (3, 3));
        assert_ne!(zero, ones);
        let (stats, found) = scan(&[zero, ones]);
        every_container_opened(&stats, 2, &found);
        assert_eq!(
            filed(&found, "emdf.container_padding"),
            Some((1, frame_at(1), frame_at(1))),
            "{found:?}"
        );
        let rule = RuleId::from_id("emdf.container_padding").expect("in the catalog");
        assert_eq!(rule.info().severity, Severity::Info);
    }

    /// One payload of no bytes, its configuration five bits, with the
    /// payload id written as the five bits of `id` (and `escape`, the
    /// `variable_bits(5)` after 0x1F, if any).
    ///
    /// ```text
    /// <id> <escape>            emdf_payload_id
    /// 0000 1                   no sample offset, duration, group id or codec data; discarded
    /// 00000000 0               payload size 0
    /// ```
    fn empty_payload(id: &str, escape: &str) -> String {
        format!("{id} {escape} 0000 1 00000000 0 ")
    }

    /// The payload ids clause H.2.2.2.4 defines are 1 to 7 (Table H.2.3),
    /// and ETSI TS 103 420 adds 11 and 14 (Table 55). Frame 0 carries
    /// payloads 8, 9, 12 and, by the escape, 31 = 0x1F + 0: four ids no table
    /// defines, each filed under `emdf.payload_unknown`, information, once a
    /// payload. Frame 1 carries 1 and 2, which are defined and read: nothing
    /// is filed for them. Every payload is still counted by its id.
    #[test]
    fn an_undefined_payload_id_is_counted_as_unknown() {
        let undefined = bits(&format!(
            "00 000 {}{}{}{}00000 01 00 01011010",
            empty_payload("01000", ""),
            empty_payload("01001", ""),
            empty_payload("01100", ""),
            empty_payload("11111", "00000 0"),
        ));
        let read = bits(&format!(
            "00 000 {}{}00000 01 00 01011010",
            empty_payload("00001", ""),
            empty_payload("00010", ""),
        ));
        let ids: Vec<u32> = container::parse_evolution(&undefined)
            .unwrap()
            .payloads
            .iter()
            .map(|p| p.id)
            .collect();
        assert_eq!(ids, [8, 9, 12, 31]);
        let (stats, found) = scan(&[undefined, read]);
        every_container_opened(&stats, 2, &found);
        assert_eq!(
            stats.payload_ids,
            BTreeMap::from([(1, 1), (2, 1), (8, 1), (9, 1), (12, 1), (31, 1)])
        );
        assert_eq!(
            filed(&found, "emdf.payload_unknown"),
            Some((4, frame_at(0), frame_at(0))),
            "{found:?}"
        );
        assert_eq!(filed(&found, "emdf.payload_unparsed"), None, "{found:?}");
        let rule = RuleId::from_id("emdf.payload_unknown").expect("in the catalog");
        assert_eq!(rule.info().severity, Severity::Info);
    }

    /// Payload ids 3 to 7 are defined (Table H.2.3: E-AC-3 substream
    /// structure, DRC for portable devices, programme language, external
    /// data, headphone rendering) and oadec reads none of them. Frame 0
    /// carries the five: each is filed under `emdf.payload_unparsed`,
    /// information, and none under `emdf.payload_unknown`. Frame 1 carries
    /// 1 and 2, which oadec reads: nothing is filed for them.
    #[test]
    fn a_defined_payload_oadec_does_not_read_is_named() {
        let unread = bits(&format!(
            "00 000 {}{}{}{}{}00000 01 00 01011010",
            empty_payload("00011", ""),
            empty_payload("00100", ""),
            empty_payload("00101", ""),
            empty_payload("00110", ""),
            empty_payload("00111", ""),
        ));
        let read = bits(&format!(
            "00 000 {}{}00000 01 00 01011010",
            empty_payload("00001", ""),
            empty_payload("00010", ""),
        ));
        let (stats, found) = scan(&[unread, read]);
        every_container_opened(&stats, 2, &found);
        assert_eq!(
            stats.payload_ids.keys().copied().collect::<Vec<_>>(),
            [1, 2, 3, 4, 5, 6, 7]
        );
        assert_eq!(
            filed(&found, "emdf.payload_unparsed"),
            Some((5, frame_at(0), frame_at(0))),
            "{found:?}"
        );
        assert_eq!(filed(&found, "emdf.payload_unknown"), None, "{found:?}");
        let rule = RuleId::from_id("emdf.payload_unparsed").expect("in the catalog");
        assert_eq!(rule.info().severity, Severity::Info);
    }

    /// Six bytes a skip field that carries no EMDF may hold by chance: the
    /// sync word 0x5838, a length of 2, and `00 10`, which reads as version
    /// 0, key_id 0, no payload, a primary word of 8 bits and no secondary
    /// (clause H.2.1.1, H.2.2.4.1 Table H.2.5), with two bits of the
    /// container left for the word.
    ///
    /// ```text
    /// 00 000 00000             version 0, key_id 0, no payload
    /// 01 00 00                 an 8-bit primary word, no secondary, 2 bits left
    /// ```
    const CUT_BY_CHANCE: [u8; 6] = [0x58, 0x38, 0x00, 0x02, 0x00, 0x10];

    /// The rules that fired, with how often.
    fn fired(diag: &Diag) -> Vec<(RuleId, u64)> {
        diag.iter().map(|(rule, t)| (rule, t.count)).collect()
    }

    /// A container that opens: no payload and an 8-bit primary word.
    pub(super) fn opens() -> Vec<u8> {
        skip_field(&bits("00 000 00000 01 00 01011010 00"))
    }

    /// The six bytes cut in their protection, behind and before bytes that
    /// hold no sync word.
    pub(super) fn cut_field() -> Vec<u8> {
        let mut field = vec![0x11; 5];
        field.extend(CUT_BY_CHANCE);
        field.extend([0x22; 3]);
        field
    }

    /// The pass over `fields`, a frame each from frame 0, of a substream
    /// that declares the JOC extension from frame `declares` on, filed to
    /// the end; and the pass with the findings in it.
    fn pass_over(fields: &[Vec<u8>], declares: Option<u64>) -> Pass {
        let mut stats = EmdfStats::default();
        let mut diag = Diag::default();
        for (frame, field) in fields.iter().enumerate() {
            let frame = frame as u64;
            let declared = declares.is_some_and(|d| frame >= d);
            let skip: Vec<Vec<u8>> = if field.is_empty() {
                Vec::new()
            } else {
                vec![field.clone()]
            };
            stats.scan(frame, &skip, declared, &mut diag);
            stats.declares_joc |= declared;
        }
        stats.file_missing(&mut diag);
        Pass {
            emdf: stats,
            diag,
            ..Pass::default()
        }
    }

    /// In a stream that carries no EMDF -- not one container opens and no
    /// frame declares the JOC extension, as in the skip fields of the two
    /// AC-3 clips `skip_fields_that_carry_no_emdf_are_not_a_fault` is about
    /// -- the six bytes are what they were before round 7: a false sync, in
    /// a frame without a container that is no fault. Nothing is filed and
    /// the stream is clean, for `verify` and for a delivery (round 7 fix,
    /// P2).
    #[test]
    fn a_cut_candidate_of_a_stream_without_emdf_is_a_false_sync() {
        assert!(matches!(
            container::parse_emdf_with_sync(&CUT_BY_CHANCE),
            Err(ContainerError::ProtectionTruncated(_))
        ));
        let pass = pass_over(&[cut_field(), cut_field(), cut_field()], None);
        let e = &pass.emdf;
        assert_eq!(
            (e.containers, e.protection_truncated, e.false_syncs),
            (0, 0, 3)
        );
        assert_eq!((e.container_errors, e.missing_containers()), (3, 0));
        // three frames without a container, each of which held a cut alone:
        // counted, and kept as no more than that (round 8, P1)
        assert_eq!(e.held_frames.count, 3);
        assert!(e.missing_frames().is_empty());
        assert_eq!(e.first_error, None);
        assert!(pass.diag.is_empty(), "{:?}", fired(&pass.diag));
        assert!(is_clean(&pass, 0, 0), "verify called it non-conformant");
        assert!(findings(&pass, 0, 0).is_clean(), "a delivery failed on it");
        assert_eq!(disagreement(&pass, 0, 0), None);
    }

    /// Whether a stream carries EMDF is known once a container opens or a
    /// frame declares the JOC extension, which may come after the six bytes.
    /// Those that came before are named then, at their own frames, as those
    /// after are at once: `emdf.protection_truncated`, an error, and the
    /// frames that held them have their container (round 7 fix, P2).
    #[test]
    fn a_cut_candidate_before_the_stream_shows_emdf_is_named_when_it_does() {
        // a container opens in frame 1, between two cut ones
        let pass = pass_over(&[cut_field(), opens(), cut_field()], None);
        let e = &pass.emdf;
        assert_eq!(
            (e.containers, e.protection_truncated, e.false_syncs),
            (1, 2, 0)
        );
        assert_eq!((e.container_errors, e.missing_containers()), (0, 0));
        assert!(e.missing_frames().is_empty() && e.first_missing.is_none());
        assert_eq!(fired(&pass.diag), [(RuleId::EmdfProtectionTruncated, 2)]);
        let cut = pass.diag.get(RuleId::EmdfProtectionTruncated).unwrap();
        assert_eq!((cut.first.at, cut.last), (frame_at(0), frame_at(2)));
        assert!(
            e.first_error
                .as_deref()
                .is_some_and(|m| m.starts_with("frame 0: ")),
            "{:?}",
            e.first_error
        );
        assert!(!is_clean(&pass, 0, 0));
        assert_eq!(disagreement(&pass, 0, 0), None);

        // a cut one in frame 0, the extension declared from frame 2 on with
        // no skip field in frame 1 or 2: not one container opens, and the
        // stream carries EMDF all the same
        let pass = pass_over(&[cut_field(), Vec::new(), Vec::new()], Some(2));
        let e = &pass.emdf;
        assert_eq!(
            (e.containers, e.protection_truncated, e.false_syncs),
            (0, 1, 0)
        );
        // frame 2 lost its container; frame 1 declared nothing and lost none
        assert_eq!(e.missing_frames(), [2]);
        assert_eq!(e.missing_containers(), 1);
        assert_eq!(
            fired(&pass.diag),
            [
                (RuleId::EmdfMissingContainer, 1),
                (RuleId::EmdfProtectionTruncated, 1)
            ]
        );
        assert_eq!(
            pass.diag
                .get(RuleId::EmdfProtectionTruncated)
                .unwrap()
                .first
                .at,
            frame_at(0)
        );
        assert_eq!(disagreement(&pass, 0, 0), None);

        // where the stream has shown it carries EMDF, the six bytes are
        // named at once, as before this fix
        let pass = pass_over(&[opens(), cut_field()], None);
        assert_eq!(
            (pass.emdf.protection_truncated, pass.emdf.false_syncs),
            (1, 0)
        );
        assert_eq!(fired(&pass.diag), [(RuleId::EmdfProtectionTruncated, 1)]);
        assert_eq!(
            pass.diag
                .get(RuleId::EmdfProtectionTruncated)
                .unwrap()
                .first
                .at,
            frame_at(1)
        );
    }

    /// TS 103 420, Table 55: a frame carries one Object Audio Metadata
    /// payload (id 11) and one JOC payload (id 14) at most. Frame 0 carries
    /// one of each, frame 1 two of id 11: frame 1 is filed under
    /// `emdf.payload_frequency`, a warning (round 10).
    ///
    /// ```text
    /// 00 000                   version 0, key_id 0
    /// 01011|01110 0 0 0 0 1    payload id 11 or 14, no smploffst, duration,
    ///                          group id or codec data; discard
    /// 00000000 0               payload size 0
    /// 00000 01 00 01011010     the end, an 8-bit primary word
    /// ```
    #[test]
    fn a_payload_carried_twice_in_a_frame_is_named() {
        let payload = |id: &str| format!("{id} 0 0 0 0 1 00000000 0 ");
        let body = |ids: [&str; 2]| {
            bits(&format!(
                "00 000 {}{}00000 01 00 01011010",
                payload(ids[0]),
                payload(ids[1])
            ))
        };
        let (stats, found) = scan(&[body(["01011", "01110"]), body(["01011", "01011"])]);
        assert_eq!(stats.containers, 2, "{found:?}");
        assert_eq!(
            filed(&found, "emdf.payload_frequency"),
            Some((1, frame_at(1), frame_at(1))),
            "{found:?}"
        );
        let rule = RuleId::from_id("emdf.payload_frequency").expect("in the catalog");
        assert_eq!(rule.info().severity, Severity::Warning);
    }
}

/// Round 8, P1: what a pass over the skip fields keeps of the cuts it holds
/// and of the frames that lost their container, and what that costs.
///
/// A stream whose skip fields carry six bytes that read as a cut container
/// in every frame, and never show that it carries EMDF, used to keep a
/// record of every one of them and of every frame, and to walk the records
/// it held at every frame: memory and time grew with the stream, and time
/// with its square. The counts are what `verify` reports, and they stay
/// exact whatever is kept; what is kept in full is bounded by
/// [`EmdfStats::kept_bound`]. Every frame count below is a multiple of that
/// bound, so that a pass that keeps a record a frame is told from one that
/// keeps the bound; a pass that lists every finding has none, and is run
/// over a multiple of [`EVERY`] frames.
#[cfg(test)]
mod r8_bounds {
    use super::r7_emdf::{cut_field, opens};
    use super::*;

    /// Frames that keep the bound of a pass listing `limit` findings a
    /// rule this many times over.
    const OVER: usize = 16;

    /// The limits a pass is run with: the default listing, and every
    /// finding listed (`--max-per-rule 0`).
    const LIMITS: [usize; 2] = [Diag::DEFAULT_MAX_PER_RULE, 0];

    /// The limits that bound what a pass keeps: the default listing, and
    /// one finding a rule.
    const BOUNDED: [usize; 2] = [Diag::DEFAULT_MAX_PER_RULE, 1];

    /// What a frame count is a multiple of where a pass lists every finding
    /// and keeps every record.
    const EVERY: usize = 64;

    /// The frames a test runs a pass listing `limit` findings a rule over:
    /// [`OVER`] times its bound.
    fn frames(limit: usize) -> usize {
        OVER * EmdfStats::kept_bound(limit).unwrap_or(EVERY)
    }

    /// Bytes of a skip field that hold no sync word: other data, as two AC-3
    /// clips of the corpus carry it.
    fn other_data() -> Vec<u8> {
        vec![0x11; 8]
    }

    /// A pass over `fields`, a frame each from frame 0, of a substream that
    /// never declares the JOC extension, listing `limit` findings a rule and
    /// filed to the end; with the most records of each kind it kept at the
    /// end of any frame.
    fn run(fields: &[Vec<u8>], limit: usize) -> (Pass, (usize, usize)) {
        let mut stats = EmdfStats::default();
        let mut diag = Diag::new(limit);
        let mut peak = (0, 0);
        for (frame, field) in fields.iter().enumerate() {
            let skip: Vec<Vec<u8>> = if field.is_empty() {
                Vec::new()
            } else {
                vec![field.clone()]
            };
            stats.scan(frame as u64, &skip, false, &mut diag);
            let (held, missing) = stats.kept();
            peak = (peak.0.max(held), peak.1.max(missing));
        }
        stats.file_missing(&mut diag);
        let pass = Pass {
            emdf: stats,
            diag,
            ..Pass::default()
        };
        (pass, peak)
    }

    /// The frames of the findings of `rule` listed in full.
    fn listed(diag: &Diag, rule: RuleId) -> Vec<u64> {
        diag.get(rule).map_or_else(Vec::new, |t| {
            t.listed.iter().filter_map(|f| f.at.unit).collect()
        })
    }

    /// What the findings of `rule` should list of the frames `frames`.
    fn first_of(frames: &[u64], limit: usize) -> Vec<u64> {
        let listed = if limit == 0 { frames.len() } else { limit };
        frames.iter().copied().take(listed).collect()
    }

    /// Cuts held past the bound and named when the stream shows it carries
    /// EMDF, among frames that lost their container and frames that hold
    /// nothing: every count is the one the frames make, the frames that held
    /// a cut alone have their container after all, and the findings list
    /// the frames they listed before round 8, at their first and last place.
    ///
    /// Frame `f` below `n` holds a cut alone when `f % 4 == 0`, nothing when
    /// it is 1 or 2, and other data when it is 3. Frame `n` holds a cut and a
    /// container that opens, which names every cut held; frame `n + 1` a
    /// cut, named at once; frame `n + 2` other data again.
    #[test]
    fn naming_held_cuts_keeps_every_count() {
        for limit in LIMITS {
            let n = 4 * frames(limit);
            let mut fields: Vec<Vec<u8>> = (0..n)
                .map(|f| match f % 4 {
                    0 => cut_field(),
                    3 => other_data(),
                    _ => Vec::new(),
                })
                .collect();
            let mut shows = cut_field();
            shows.extend(opens());
            fields.extend([shows, cut_field(), other_data()]);
            let (pass, (held, missing)) = run(&fields, limit);
            let e = &pass.emdf;
            // the frames that held a cut alone and those that held other
            // data are kept together within the bound, not each within it
            if let Some(bound) = EmdfStats::kept_bound(limit) {
                assert!(
                    held <= bound && missing <= bound,
                    "limit {limit}: kept {held} cuts and {missing} frames that lost their \
                     container; the bound is {bound}"
                );
            }

            let cut: Vec<u64> = (0..n as u64)
                .filter(|f| f % 4 == 0)
                .chain([n as u64, n as u64 + 1])
                .collect();
            let lost: Vec<u64> = (0..n as u64)
                .filter(|f| f % 4 == 3)
                .chain([n as u64 + 2])
                .collect();
            assert_eq!(e.containers, 1, "limit {limit}");
            assert_eq!(e.protection_truncated, cut.len() as u64, "limit {limit}");
            assert_eq!(e.false_syncs, 0, "limit {limit}");
            assert_eq!(e.container_errors, lost.len() as u64, "limit {limit}");
            assert_eq!(e.missing_containers(), lost.len() as u64, "limit {limit}");
            assert_eq!(e.first_missing, Some(lost[0]), "limit {limit}");
            assert!(
                e.first_error
                    .as_deref()
                    .is_some_and(|m| m.starts_with("frame 0: ")),
                "limit {limit}: {:?}",
                e.first_error
            );
            for (rule, frames) in [
                (RuleId::EmdfProtectionTruncated, &cut),
                (RuleId::EmdfMissingContainer, &lost),
            ] {
                let t = pass.diag.get(rule).expect("filed");
                assert_eq!(t.count, frames.len() as u64, "{rule:?}, limit {limit}");
                assert_eq!(t.first.at, frame_at(frames[0]), "{rule:?}, limit {limit}");
                assert_eq!(
                    t.last,
                    frame_at(*frames.last().expect("frames")),
                    "{rule:?}, limit {limit}"
                );
                assert_eq!(
                    listed(&pass.diag, rule),
                    first_of(frames, limit),
                    "{rule:?}, limit {limit}"
                );
            }
            assert_eq!(disagreement(&pass, 0, 0), None, "limit {limit}");
            assert!(!is_clean(&pass, 0, 0), "limit {limit}");
        }
    }

    /// A rule and its counter are one fact told twice (`disagreement`, which
    /// a debug build asserts at the end of every pass): past the bound too,
    /// in a stream that never shows it carries EMDF and in one that shows it
    /// in its last frame.
    #[test]
    fn findings_and_counters_agree_past_the_bound() {
        for limit in LIMITS {
            let n = frames(limit);
            let never = vec![cut_field(); n];
            let (pass, _) = run(&never, limit);
            assert_eq!(
                (pass.emdf.false_syncs, pass.emdf.container_errors),
                (n as u64, n as u64),
                "limit {limit}"
            );
            assert_eq!(pass.emdf.missing_containers(), 0, "limit {limit}");
            assert!(pass.diag.is_empty(), "limit {limit}");
            assert_eq!(disagreement(&pass, 0, 0), None, "limit {limit}");
            assert!(is_clean(&pass, 0, 0), "limit {limit}");

            let mut last = never;
            last.push(opens());
            let (pass, _) = run(&last, limit);
            let e = &pass.emdf;
            assert_eq!(
                (e.protection_truncated, e.false_syncs, e.container_errors),
                (n as u64, 0, 0),
                "limit {limit}"
            );
            let t = pass
                .diag
                .get(RuleId::EmdfProtectionTruncated)
                .expect("filed");
            assert_eq!(t.magnitude, n as u64, "limit {limit}");
            assert_eq!(t.last, frame_at(n as u64 - 1), "limit {limit}");
            assert_eq!(disagreement(&pass, 0, 0), None, "limit {limit}");
        }
    }

    /// Six bytes that read as a cut container in every frame of a stream
    /// that never shows it carries EMDF are counted, as the false syncs they
    /// turn out to be, and not kept: at no frame does the pass hold more
    /// cuts, or more frames that lost their container, than the bound. When
    /// the stream shows it carries EMDF in its last frame, every cut is named
    /// and the walk that names them goes over each once.
    #[test]
    fn held_cuts_are_counted_not_kept() {
        for limit in BOUNDED {
            let bound = EmdfStats::kept_bound(limit).expect("a bound");
            let n = frames(limit);
            let never = vec![cut_field(); n];
            let (pass, (held, missing)) = run(&never, limit);
            let e = &pass.emdf;
            assert_eq!(
                (e.false_syncs, e.container_errors, e.protection_truncated),
                (n as u64, n as u64, 0),
                "limit {limit}"
            );
            assert_eq!(e.first_missing, Some(0), "limit {limit}");
            assert!(
                held <= bound && missing <= bound,
                "limit {limit}: {n} frames kept {held} cuts and {missing} frames that lost \
                 their container; the bound is {bound}"
            );

            let mut last = never;
            last.push(opens());
            let (pass, (held, missing)) = run(&last, limit);
            assert_eq!(pass.emdf.protection_truncated, n as u64, "limit {limit}");
            assert!(
                held <= bound && missing <= bound,
                "limit {limit}: {n} frames kept {held} cuts and {missing} frames that lost \
                 their container before they were named; the bound is {bound}"
            );
            // marking the cut of each frame and naming it, once each
            assert!(
                pass.emdf.walked <= 2 * n as u64,
                "limit {limit}: {} records walked for {n} cuts",
                pass.emdf.walked
            );
        }
    }

    /// The entry point of the fuzz target carries what a frame declares on,
    /// as `verify` does: a stream whose frame declared the JOC extension
    /// carries EMDF from that frame on, whatever the frames after it
    /// declare, so a frame without a skip field there lost its container,
    /// and a cut read after it is named at once.
    #[test]
    fn the_fuzz_entry_point_carries_what_a_frame_declares() {
        let limit = Diag::DEFAULT_MAX_PER_RULE;
        let s = emdf_scan_frames(&[(Vec::new(), true)], limit);
        assert_eq!((s.container_errors, s.missing_containers), (1, 1), "{s:?}");
        assert!(s.agree, "{s:?}");

        let s = emdf_scan_frames(
            &[(vec![cut_field()], true), (vec![cut_field()], false)],
            limit,
        );
        assert_eq!((s.protection_truncated, s.false_syncs), (2, 0), "{s:?}");
        assert!(s.agree, "{s:?}");
    }

    /// The entry point of the fuzz target `emdf_scan_frames` is the pass:
    /// what it gives of a stream whose cuts are named in its last frame is
    /// what the pass counts, within the bound, findings and counters agreeing.
    #[test]
    fn the_fuzz_entry_point_is_the_pass() {
        let limit = Diag::DEFAULT_MAX_PER_RULE;
        let n = frames(limit);
        let mut fields: Vec<(Vec<Vec<u8>>, bool)> = vec![(vec![cut_field()], false); n];
        fields.push((vec![opens()], false));
        let s = emdf_scan_frames(&fields, limit);
        assert_eq!(
            (
                s.containers,
                s.protection_truncated,
                s.false_syncs,
                s.container_errors
            ),
            (1, n as u64, 0, 0)
        );
        assert!(s.agree);
        let bound = s.bound.expect("a bound");
        assert!(s.most_kept.0 <= bound && s.most_kept.1 <= bound, "{s:?}");
    }

    /// A pass that lists every finding of a rule (`--max-per-rule 0`) keeps
    /// every record, as it did before round 8: a cut it named past a bound
    /// could not be counted without being listed, and the counts stay exact.
    /// Round 8 left the bound of such a pass open (K16); this is what it
    /// does until it is settled. A frame that held a cut alone is counted
    /// and not kept whatever the limit: no finding ever lists it.
    #[test]
    fn a_pass_that_lists_every_finding_keeps_every_record() {
        let n = frames(0);
        let mut fields = vec![cut_field(); n];
        fields.extend(vec![other_data(); n]);
        let (pass, (held, missing)) = run(&fields, 0);
        assert_eq!((held, missing), (n, n));
        assert_eq!(pass.emdf.held_frames.count, n as u64);
        // counted, never listed, so none is kept, bound or not
        assert!(pass.emdf.held_frames.first.is_empty());
        assert_eq!(pass.emdf.false_syncs, n as u64);
    }

    /// A pass over a stream that never shows it carries EMDF costs time in
    /// proportion to its frames. Every frame whose skip fields held a cut and
    /// nothing else marks its own cut; it walked every cut held so far, the
    /// whole stream before it, which made the pass quadratic in the frames
    /// of the stream whether or not it ever carried EMDF (X-C, `eac3.rs`
    /// line 1197 at round 7).
    #[test]
    fn emdf_absent_scan_is_linear() {
        for limit in LIMITS {
            let n = frames(limit);
            let (pass, _) = run(&vec![cut_field(); n], limit);
            assert_eq!(pass.emdf.false_syncs, n as u64, "limit {limit}");
            assert!(
                pass.emdf.walked <= n as u64,
                "limit {limit}: {} records walked to mark {n} cuts, one a frame",
                pass.emdf.walked
            );
        }
    }
}

/// Round 7, P3: the rules of what an Object Audio Metadata payload carries
/// that nothing reads, and of the reserved values round 7 adds, on the AC-3
/// family: what the pass over the skip fields files for payloads written bit
/// by bit (`crate::oamd::vectors`), each in a container of its own frame. A
/// finding is looked for by the name of its rule, as the tests were written
/// before the rules were in the catalog; only the `oamd.` rules are asked.
///
/// The container is written out from ETSI TS 102 366 V1.4.1 clause H.2.2:
/// version 0, key id 0, payload id 11 configured as Dolby's encoder
/// configures it (no sample offset, no duration, group 0, frame aligned,
/// priority 0), the end of the payloads, a primary protection of one byte
/// (code 1) and no secondary one.
#[cfg(test)]
mod r7_oamd {
    use super::*;
    use crate::oamd::vectors as V;

    fn id(suffix: &str) -> &'static str {
        match suffix {
            "unknown_element" => "oamd.unknown_element",
            "unread_element" => "oamd.unread_element",
            "padding" => "oamd.padding",
            "reserved_value" => "oamd.reserved_value",
            _ => unreachable!("{suffix}"),
        }
    }

    /// A skip field holding one container with the payload `data` as id 11.
    fn skip_field(data: &[u8]) -> Vec<u8> {
        let mut bits: Vec<bool> = Vec::new();
        let mut put = |n: u32, v: u64| {
            for i in (0..n).rev() {
                bits.push((v >> i) & 1 == 1);
            }
        };
        put(2, 0); // emdf_version
        put(3, 0); // key_id
        put(5, 11); // emdf_payload_id: OAMD
        put(1, 0); // smploffste
        put(1, 0); // duratione
        put(1, 1); // groupide
        put(3, 0); // groupid: variable_bits(2), one group of 0
        put(1, 0); // codecdatae
        put(1, 0); // discard_unknown_payload
        put(1, 1); // payload_frame_aligned
        put(1, 0); // create_duplicate
        put(1, 0); // remove_duplicate
        put(5, 0); // priority
        put(2, 0); // proc_allowed
        assert!(data.len() < 256);
        put(8, data.len() as u64); // emdf_payload_size: variable_bits(8)
        put(1, 0); // its read_more
        for &b in data {
            put(8, u64::from(b));
        }
        put(5, 0); // the end of the payloads
        put(2, 1); // protection_length_primary: one byte
        put(2, 0); // protection_length_secondary: none
        put(8, 0); // protection_bits_primary
        while !bits.len().is_multiple_of(8) {
            bits.push(false);
        }
        let body: Vec<u8> = bits
            .chunks(8)
            .map(|c| c.iter().fold(0u8, |a, &b| (a << 1) | u8::from(b)))
            .collect();
        let mut out = vec![0x58, 0x38];
        out.extend((body.len() as u16).to_be_bytes());
        out.extend(body);
        out
    }

    /// The `oamd.` findings of the payloads, one frame each:
    /// (rule, count, first message).
    fn filed(payloads: &[Vec<u8>]) -> Vec<(&'static str, u64, String)> {
        let mut stats = EmdfStats::default();
        let mut diag = Diag::default();
        for (frame, bytes) in payloads.iter().enumerate() {
            stats.scan(frame as u64, &[skip_field(bytes)], true, &mut diag);
        }
        assert_eq!(stats.oamd_ok, payloads.len() as u64, "every payload parses");
        diag.iter()
            .filter(|(rule, _)| rule.info().id.starts_with("oamd."))
            .map(|(rule, t)| (rule.info().id, t.count, t.first.message.clone()))
            .collect()
    }

    fn counts(found: &[(&'static str, u64, String)]) -> Vec<(&'static str, u64)> {
        found.iter().map(|(r, n, _)| (*r, *n)).collect()
    }

    fn message(found: &[(&'static str, u64, String)], suffix: &str) -> String {
        found
            .iter()
            .find(|(r, ..)| *r == id(suffix))
            .map(|(.., m)| m.clone())
            .unwrap_or_default()
    }

    /// Table 26 reserves id 3. One finding per payload that carries one:
    /// two payloads, two findings, the id, size and discard flag in the
    /// message; the payload without one files nothing.
    #[test]
    fn unknown_element_id_3_fires_the_rule_once_per_payload() {
        let found = filed(&[V::unknown_id_3(), V::clean(), V::unknown_id_3()]);
        assert_eq!(counts(&found), [(id("unknown_element"), 2)], "{found:?}");
        let text = message(&found, "unknown_element");
        assert!(
            text.contains("element ids 3 (2 bytes, discard 1)"),
            "{text}"
        );
        assert!(text.contains("table 26"), "{text}");
        assert_eq!(filed(&[V::clean()]), []);
    }

    /// Every other id table 26 reserves, each alone.
    #[test]
    fn unknown_ids_0_4_6_and_15_each_fire() {
        for element in [0, 4, 6, 15] {
            let found = filed(&[V::unknown_id(element)]);
            assert_eq!(counts(&found), [(id("unknown_element"), 1)], "id {element}");
            let text = message(&found, "unknown_element");
            assert!(
                text.contains(&format!("element ids {element} (1 byte, discard 0)")),
                "{text}"
            );
        }
    }

    /// An extended object element with no object element before it.
    #[test]
    fn extended_before_object_fires_unread_element() {
        let found = filed(&[V::extended_before_object()]);
        assert_eq!(counts(&found), [(id("unread_element"), 1)], "{found:?}");
        let text = message(&found, "unread_element");
        assert!(
            text.contains("element 0: an extended object element with no object element before it"),
            "{text}"
        );
    }

    /// Two object elements and an extended object element after them: the
    /// second object element and the extended one, in one finding.
    #[test]
    fn extended_after_second_object_fires_unread_element() {
        let found = filed(&[V::extended_after_second_object()]);
        assert_eq!(counts(&found), [(id("unread_element"), 1)], "{found:?}");
        let text = message(&found, "unread_element");
        assert!(
            text.contains("element 1: a second element of id 1"),
            "{text}"
        );
        assert!(
            text.contains("element 2: an extended object element after a second object element"),
            "{text}"
        );
    }

    /// A second trim element.
    #[test]
    fn second_trim_element_fires_unread_element() {
        let found = filed(&[V::second_trim()]);
        assert_eq!(counts(&found), [(id("unread_element"), 1)], "{found:?}");
        let text = message(&found, "unread_element");
        assert!(
            text.contains("element 2: a second element of id 2"),
            "{text}"
        );
    }

    /// Table 27 reserves `alternate_object_data_id_idx` 1 to 15.
    #[test]
    fn alternate_id_1_on_the_first_object_element_fires() {
        let found = filed(&[V::alternate_id_1()]);
        assert_eq!(counts(&found), [(id("unread_element"), 1)], "{found:?}");
        let text = message(&found, "unread_element");
        assert!(
            text.contains(
                "element 0: read with alternate_object_data_id_idx 1, which table 27 reserves"
            ),
            "{text}"
        );
    }

    /// The message says "kept unread" of the elements that are, each, and
    /// not of an element that is read: the alternate set is read, its
    /// `alternate_object_data_id_idx` is what is reserved (round 7 fix, P2).
    #[test]
    fn kept_unread_is_said_only_of_what_is_kept_unread() {
        let read = message(&filed(&[V::alternate_id_1()]), "unread_element");
        assert_eq!(
            read,
            "element 0: read with alternate_object_data_id_idx 1, which table 27 reserves"
        );
        let unread = message(
            &filed(&[V::extended_after_second_object()]),
            "unread_element",
        );
        assert_eq!(
            unread,
            "element 1: a second element of id 1, kept unread; element 2: an extended object element after a second object element, kept unread"
        );
        let trim = message(&filed(&[V::second_trim()]), "unread_element");
        assert_eq!(trim, "element 2: a second element of id 2, kept unread");
        let before = message(&filed(&[V::extended_before_object()]), "unread_element");
        assert_eq!(
            before,
            "element 0: an extended object element with no object element before it, kept unread"
        );
    }

    /// Table 36 reserves `trim_surround` 0 to 3; code 5 is -1.5 dB.
    #[test]
    fn reserved_trim_surround_code_2_counts_as_reserved_value() {
        let found = filed(&[V::trim_surround(2)]);
        assert_eq!(counts(&found), [(id("reserved_value"), 1)], "{found:?}");
        let text = message(&found, "reserved_value");
        assert!(
            text.contains("1 trim values of a reserved code (tables 36 and 37)"),
            "{text}"
        );
        assert_eq!(filed(&[V::trim_surround(5)]), []);
    }

    /// Table 33 reserves `global_trim_mode` 3.
    #[test]
    fn global_trim_mode_3_counts_as_reserved_value() {
        let found = filed(&[V::global_trim_mode_3()]);
        assert_eq!(counts(&found), [(id("reserved_value"), 1)], "{found:?}");
        let text = message(&found, "reserved_value");
        assert!(
            text.contains("1 trim elements of global_trim_mode 3 (table 33)"),
            "{text}"
        );
    }

    /// Table 42 reserves `object_div_code` 0; code 2 is 0.004026.
    #[test]
    fn object_div_code_0_counts_as_reserved_value() {
        let found = filed(&[V::divergence_code(0)]);
        assert_eq!(counts(&found), [(id("reserved_value"), 1)], "{found:?}");
        let text = message(&found, "reserved_value");
        assert!(
            text.contains("1 blocks of object_div_code 0 (table 42)"),
            "{text}"
        );
        assert_eq!(filed(&[V::divergence_code(2)]), []);
    }

    /// Table 20 reserves `zone_constraints_idx` 6 and 7.
    #[test]
    fn zone_6_counts_as_reserved_value() {
        for zone in [6, 7] {
            let found = filed(&[V::zone(zone)]);
            assert_eq!(counts(&found), [(id("reserved_value"), 1)], "zone {zone}");
            let text = message(&found, "reserved_value");
            assert!(
                text.contains("1 updates of zone_constraints_idx 6 or 7 (table 20)"),
                "{text}"
            );
        }
        assert_eq!(filed(&[V::zone(5)]), []);
    }

    /// Clause 5.6.4.14: padding is zero bits. A byte 0x01 inside the object
    /// element's size, and the trim element's two reserved bits 0b01.
    #[test]
    fn non_zero_element_padding_is_a_warning() {
        let found = filed(&[V::element_padding()]);
        assert_eq!(counts(&found), [(id("padding"), 1)], "{found:?}");
        let text = message(&found, "padding");
        assert!(
            text.contains("element 0: padding that is not zero"),
            "{text}"
        );
        let found = filed(&[V::trim_reserved_bits()]);
        assert_eq!(counts(&found), [(id("padding"), 1)], "{found:?}");
        let text = message(&found, "padding");
        assert!(
            text.contains("1 trim elements with reserved bits that are not zero"),
            "{text}"
        );
    }

    /// A byte 0x80 after the last element.
    #[test]
    fn non_zero_trailing_padding_is_a_warning() {
        let found = filed(&[V::trailing_padding()]);
        assert_eq!(counts(&found), [(id("padding"), 1)], "{found:?}");
        let text = message(&found, "padding");
        assert!(
            text.contains("padding after the last element that is not zero"),
            "{text}"
        );
    }

    /// The four are warnings with no counter of the time before rules had
    /// names: none fails a stream unless asked to.
    #[test]
    fn the_round_7_oamd_rules_are_warnings() {
        for suffix in [
            "unknown_element",
            "unread_element",
            "padding",
            "reserved_value",
        ] {
            let rule = RuleId::from_id(id(suffix)).unwrap_or_else(|| panic!("{}", id(suffix)));
            assert_eq!(rule.info().severity, Severity::Warning, "{suffix}");
            assert_eq!(rule.info().legacy_counter, None, "{suffix}");
        }
    }
}

/// Round 7 fix (P4): a decode of the core alone (`--core-only`) keeps the
/// channels of the first frame's core, as the decode of the programme keeps
/// the programme's ([`oadec_eac3::LayoutPolicy::Fixed`]): a frame whose core
/// carries another set of channels has each matched by its location, silence
/// where it has none and nothing of the channels the first core did not have.
///
/// The streams are two fixtures laid end to end, each a single independent
/// substream, so that the programme is the core and the decode of the
/// programme is what the core alone must give, byte for byte.
#[cfg(test)]
mod r7_core_only {
    use super::*;
    use crate::decode::PcmBytes;

    fn fixture(relative: &str) -> Vec<u8> {
        let path = format!("{}/../{relative}", env!("CARGO_MANIFEST_DIR"));
        std::fs::read(&path).unwrap_or_else(|e| panic!("{path}: {e}"))
    }

    /// 63 frames of 5.1 (`acmod 7` and LFE, coded L C R Ls Rs LFE).
    fn surround() -> Vec<u8> {
        fixture("oadec-cli/tests/fixtures/authored-scene.ec3")
    }

    /// 63 frames of stereo (`acmod 2`, L R), at the same rate and with as
    /// many samples to a frame.
    fn stereo() -> Vec<u8> {
        fixture("oadec-eac3/tests/fixtures/eac3-20-coupled.ec3")
    }

    /// A TrueHD track of a disc can begin with a frame of its AC-3 core, and
    /// is no stream of that core.
    #[test]
    fn a_truehd_stream_behind_an_ac3_frame_is_not_of_the_ac3_family() {
        let truehd = fixture("oadec-cli/tests/fixtures/authored-scene.mlp");
        let head = [&surround()[..1792], &truehd[..32 << 10]].concat();
        assert!(!is_eac3_head(&head));
        assert!(is_eac3_head(&surround()[..32 << 10]));
    }

    fn end_to_end(first: &[u8], then: &[u8]) -> Source {
        Source::memory("two fixtures", [first, then].concat())
    }

    /// An E-AC-3 decode to a file whose write fails leaves the file that was
    /// there, held by another program or not, and has nothing to say of it.
    #[cfg(windows)]
    #[test]
    fn r19_p1_an_eac3_decode_that_cannot_be_written_leaves_the_file_that_was_there() {
        use crate::output::{held, not_taken_back};
        let dir = std::env::temp_dir().join(format!("oadec-eac3-handed-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let source = Source::file(
            &std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../oadec-eac3/tests/fixtures/eac3-71-tones.ec3"),
        );
        let out = dir.join(format!("h.{}.wav", crate::output::FAILS_TO_WRITE));
        let hold = held(&out);
        std::fs::write(&out, b"old").unwrap();
        let opts = DecodeOptions {
            format: Format::Wav,
            ..options(false)
        };
        let e = decode(
            &source,
            &out,
            &opts,
            &mut std::io::sink(),
            &mut std::io::sink(),
        )
        .unwrap_err();
        assert_eq!(not_taken_back(&e), Vec::<String>::new());
        assert_eq!(std::fs::read(&out).unwrap(), b"old");
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        drop(hold);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    fn options(core_only: bool) -> DecodeOptions {
        DecodeOptions {
            format: Format::Pcm,
            order: Order::Interchange,
            drop_decoder_delay: false,
            core_only,
            dither: false,
            tpnp: true,
            ecpl_full: false,
            programme: None,
            decorrelate: false,
            aht_coupling_fill: oadec_eac3::frame::AhtCouplingFill::None,
            on_crc_error: None,
            fill_missing: false,
            sample_format: None,
            split_mono: false,
            bext: false,
        }
    }

    /// The samples, their channel count and the report of a decode.
    fn decoded(source: &Source, core_only: bool) -> (Vec<u8>, u16, Report) {
        let mut sink = PcmBytes::default();
        let report = decode_into(source, &options(core_only), &mut sink, &mut std::io::sink())
            .expect("the stream decodes");
        let channels = sink.spec.expect("a first frame").channels;
        (sink.bytes, channels, report)
    }

    /// The core alone and the programme give the same bytes in as many
    /// channels, the same verdict and the same count of layout changes.
    fn core_is_programme(source: &Source, channels: u16) {
        let (programme, wide, full) = decoded(source, false);
        let (core, narrow, alone) = decoded(source, true);
        assert_eq!((wide, narrow), (channels, channels));
        assert_eq!(core.len(), programme.len(), "as many samples");
        assert!(core == programme, "the core alone is not the programme");
        assert_eq!(
            alone.findings().verdict(),
            full.findings().verdict(),
            "the same verdict"
        );
        assert_eq!(
            alone.pass.program.layout_changes, full.pass.program.layout_changes,
            "the same layout changes"
        );
        assert!(full.pass.program.layout_changes > 0, "the layout changed");
    }

    /// The fitting itself, on a core of as many channels at other places:
    /// L C R then L R Cs (2/1, the one surround behind). L and R are taken
    /// where they are, C has no channel in the second and is silent, Cs is
    /// left out; and a frame with the
    /// channels the output began with is handed back as it came.
    #[test]
    fn a_core_of_as_many_channels_elsewhere_is_fitted_by_location() {
        use ChannelLoc::{C, Cs as S, L, R};
        let (l, r, s) = ([1.0f32; 4], [2.0f32; 4], [3.0f32; 4]);
        let silence = [0.0f32; 4];
        let fitted = fit_channels(&[L, C, R], &[L, R, S], vec![&l, &r, &s], &silence);
        assert_eq!(fitted, vec![&l[..], &silence[..], &r[..]]);
        let same = fit_channels(&[L, R, S], &[L, R, S], vec![&l, &r, &s], &silence);
        assert!(std::ptr::eq(same[1], &r[..]), "handed back as it came");
    }

    /// 5.1 and then stereo: the core loses channels. Before the fix the order
    /// of the first frame reached a channel the stereo frames do not have and
    /// the decode panicked, as the input a fuzzer found makes it.
    #[test]
    fn a_core_that_loses_channels_keeps_the_first_cores() {
        core_is_programme(&end_to_end(&surround(), &stereo()), 6);
    }

    /// Stereo and then 5.1: the core gains channels. Before the fix nothing
    /// panicked, and the two channels written were the first two the 5.1
    /// frames code, L and C, under the names L and R.
    #[test]
    fn a_core_that_gains_channels_keeps_the_first_cores() {
        core_is_programme(&end_to_end(&stereo(), &surround()), 2);
    }

    /// `compare --core-only` holds the core alone against the decode of the
    /// programme, which is what the core alone must be: every sample equal.
    #[test]
    fn compare_of_the_core_alone_matches_the_programme() {
        let dir = std::env::temp_dir().join(format!("oadec-r7-core-only-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for (name, source) in [
            ("loses", end_to_end(&surround(), &stereo())),
            ("gains", end_to_end(&stereo(), &surround())),
        ] {
            let reference = dir.join(format!("{name}.pcm"));
            std::fs::write(&reference, decoded(&source, false).0).unwrap();
            let mut out = Vec::new();
            compare(
                &source,
                &reference,
                &CompareOptions {
                    order: Order::Interchange,
                    tpnp: true,
                    ecpl_full: false,
                    core_only: true,
                    report: 0,
                    skip: 0,
                    dither: false,
                    worst: 0,
                    programme: None,
                },
                &mut out,
                &mut std::io::sink(),
            )
            .expect("the comparison runs");
            let out = String::from_utf8(out).unwrap();
            assert!(out.contains("(equal)"), "{name}: {out}");
            assert!(out.contains("MATCH (within 1e-4)"), "{name}: {out}");
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }
}

/// Round 8: the fill of a hybrid-transform coupling channel, from the
/// options of `oadec decode` to the programme decoder.
#[cfg(test)]
mod r8_aht_coupling_fill {
    use super::*;

    fn options(fill: oadec_eac3::frame::AhtCouplingFill) -> DecodeOptions {
        DecodeOptions {
            format: Format::Pcm,
            order: Order::Interchange,
            drop_decoder_delay: false,
            core_only: false,
            dither: true,
            tpnp: true,
            ecpl_full: false,
            programme: None,
            decorrelate: false,
            aht_coupling_fill: fill,
            on_crc_error: None,
            fill_missing: false,
            sample_format: None,
            split_mono: false,
            bext: false,
        }
    }

    /// The programme decoder a decode walks with is made with the fill
    /// asked for, and with nothing else changed: with the default, it is the
    /// programme every other pass decodes.
    #[test]
    fn the_fill_asked_for_reaches_the_programme_decoder() {
        for fill in [
            oadec_eac3::frame::AhtCouplingFill::None,
            oadec_eac3::frame::AhtCouplingFill::Dolby,
        ] {
            let config = program_config(&options(fill));
            assert_eq!(config.aht_coupling_fill, fill);
            let walk = Walk::new(
                Options::default(),
                config,
                oadec_eac3::OnCrcError::default(),
                0,
            );
            assert_eq!(walk.config().aht_coupling_fill, fill, "{fill:?}");
            // in whichever order a walk is told what it is for
            assert!(walk.dec.silence_allowance().is_none());
            let walk = walk.limiting_silence(true).core_only(true);
            assert!(walk.dec.silence_allowance().is_some());
        }
        assert_eq!(
            program_config(&options(oadec_eac3::frame::AhtCouplingFill::Dolby)),
            ProgramConfig {
                decorrelation: decorrelation(false),
                ..programme(None)
            }
        );
    }
}

/// Round 10 (I4): the order of the substreams of a stream (ETSI TS 102 366,
/// clauses E.1.3.1.1 and E.1.3.1.2), checked from the headers alone.
#[cfg(test)]
mod r10_substream_order {
    use super::*;
    use oadec_eac3::StreamType;

    /// The header of a 2/0 frame of six blocks at 48 kHz, of independent
    /// substream 0.
    fn independent_0() -> FrameHeader {
        let mut bytes = [0u8; 16];
        // strmtyp 0, substreamid 0, frmsiz 99; fscod 0, numblkscod 3,
        // acmod 2, lfeon 0; bsid 16
        bytes[..6].copy_from_slice(&[0x0B, 0x77, 0x00, 0x63, 0x34, 0x80]);
        FrameHeader::parse(&bytes).expect("the header")
    }

    /// A frame of the given substream: its type, id, blocks and rate.
    fn frame(stream_type: StreamType, id: u8, blocks: u8, rate: u32) -> FrameHeader {
        FrameHeader {
            stream_type,
            substream_id: id,
            blocks,
            sample_rate: rate,
            ..independent_0()
        }
    }

    fn ind(id: u8) -> FrameHeader {
        frame(StreamType::Independent, id, 6, 48_000)
    }

    fn dep(id: u8) -> FrameHeader {
        frame(StreamType::Dependent, id, 6, 48_000)
    }

    /// The rules the frames fire, with their counts; each count is the
    /// counter the pass keeps of it.
    fn fired(frames: &[FrameHeader]) -> Vec<(&'static str, u64)> {
        let mut order = SubstreamOrder::default();
        let mut diag = Diag::default();
        for (i, h) in frames.iter().enumerate() {
            order.frame(h, Location::byte(i as u64), &mut diag);
        }
        let filed = |rule| diag.get(rule).map_or(0, |t| t.count);
        assert_eq!(filed(RuleId::SubstreamOrder), order.out_of_order);
        assert_eq!(filed(RuleId::SubstreamAlignment), order.misaligned);
        diag.iter()
            .map(|(rule, t)| (rule.info().id, t.count))
            .collect()
    }

    #[test]
    fn substreams_in_their_order_say_nothing() {
        assert_eq!(independent_0(), ind(0));
        let group = [ind(0), dep(0), dep(1), ind(1), dep(0)];
        let two: Vec<_> = group.iter().chain(&group).cloned().collect();
        assert_eq!(fired(&two), []);
    }

    #[test]
    fn a_substream_out_of_its_order_is_named() {
        let order = |frames: &[FrameHeader]| assert_eq!(fired(frames), [("substream.order", 1)]);
        // a dependent substream that skips an id
        order(&[ind(0), dep(1)]);
        // an independent substream that skips an id
        order(&[ind(0), ind(2)]);
        // a stream that begins with independent substream 1
        order(&[ind(1), ind(0)]);
        // a dependent substream after a substream converted from AC-3
        order(&[frame(StreamType::Converted, 0, 6, 48_000), dep(0)]);
    }

    /// What the parser records of a frame (`oadec_eac3::Breach`) reaches
    /// `verify` under its rule, at the frame it is in. Every frame of the
    /// AC-3 fixture is given a `dialnorm` of 0, which clause 4.4.2.8
    /// reserves, and its check words again: each is filed once, as a
    /// warning, and the verdict stays clean.
    #[test]
    fn a_breach_the_parser_records_is_filed_under_its_rule() {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../oadec-eac3/tests/fixtures/ac3-20-coupled.ac3"
        );
        let mut stream = std::fs::read(path).expect("the fixture");
        let mut at = 0;
        let mut frames = 0u64;
        while at < stream.len() {
            let len = FrameHeader::parse(&stream[at..])
                .expect("a frame")
                .frame_bytes;
            // bsid, bsmod, acmod 2/0, dsurmod and lfeon come before it
            let bit = 8 * at + 40 + 5 + 3 + 3 + 2 + 1;
            for b in bit..bit + 5 {
                stream[b / 8] &= !(0x80 >> (b % 8));
            }
            oadec_eac3::repair::fix_crcs(&mut stream[at..at + len]).expect("a whole frame");
            at += len;
            frames += 1;
        }
        let source = Source::memory("a stream", stream);
        let verified =
            crate::api::verify(&source, &crate::api::VerifyOptions::default()).expect("a report");
        let json = verified.json().expect("the JSON").expect("a frame decoded");
        let rules = json["diagnostics"]["rules"].as_array().expect("rules");
        let found: Vec<_> = rules
            .iter()
            .map(|r| {
                (
                    r["id"].as_str().unwrap_or(""),
                    r["count"].as_u64(),
                    r["severity"].as_str(),
                )
            })
            .collect();
        assert_eq!(
            found,
            [("bsi.dialnorm_reserved", Some(frames), Some("warning"))],
            "{json}"
        );
        assert!(verified.clean());
    }

    /// The same for a dependent substream: every dependent syncframe of the
    /// 7.1 fixture is given a `dialnorm` of 0, and each is filed at its
    /// frame, in substream 0.
    #[test]
    fn a_breach_of_a_dependent_substream_is_filed_under_its_rule() {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../oadec-eac3/tests/fixtures/eac3-71-tones.ec3"
        );
        let mut stream = std::fs::read(path).expect("the fixture");
        let mut at = 0;
        let mut dependent = 0u64;
        while at < stream.len() {
            let header = FrameHeader::parse(&stream[at..]).expect("a frame");
            let len = header.frame_bytes;
            if header.stream_type == oadec_eac3::StreamType::Dependent {
                // dialnorm follows the 45 bits of the E-AC-3 header
                let bit = 8 * at + 45;
                for b in bit..bit + 5 {
                    stream[b / 8] &= !(0x80 >> (b % 8));
                }
                oadec_eac3::repair::fix_crcs(&mut stream[at..at + len]).expect("a whole frame");
                dependent += 1;
            }
            at += len;
        }
        assert!(dependent > 0, "the fixture has dependent substreams");
        let source = Source::memory("a stream", stream);
        let verified =
            crate::api::verify(&source, &crate::api::VerifyOptions::default()).expect("a report");
        let json = verified.json().expect("the JSON").expect("a frame decoded");
        let rules = json["diagnostics"]["rules"].as_array().expect("rules");
        let found: Vec<_> = rules
            .iter()
            .map(|r| (r["id"].as_str().unwrap_or(""), r["count"].as_u64()))
            .collect();
        assert_eq!(
            found,
            [("bsi.dialnorm_reserved", Some(dependent))],
            "{json}"
        );
    }

    #[test]
    fn independent_substreams_of_another_shape_are_named() {
        assert_eq!(
            fired(&[ind(0), frame(StreamType::Independent, 1, 3, 48_000)]),
            [("substream.alignment", 1)]
        );
        assert_eq!(
            fired(&[ind(0), frame(StreamType::Independent, 1, 6, 44_100)]),
            [("substream.alignment", 1)]
        );
    }
}

/// `verify --require-disc bd` of a stream of the family: Figure 3-4 of the
/// BDA white paper (`disc.bd_primary`).
#[cfg(test)]
mod r10_disc {
    use super::*;
    use crate::api::{Disc, VerifyOptions};
    use oadec_eac3::StreamType;

    /// A syncframe of `bytes` bytes of six blocks at `rate`: AC-3, or of
    /// the E-AC-3 substream `kind` and `id`.
    fn syncframe(ac3: bool, kind: StreamType, id: u8, bytes: usize, rate: u32) -> FrameHeader {
        let mut head = [0u8; 16];
        // strmtyp 0, substreamid 0, frmsiz 99; fscod 0, numblkscod 3,
        // acmod 2, lfeon 0; bsid 16
        head[..6].copy_from_slice(&[0x0B, 0x77, 0x00, 0x63, 0x34, 0x80]);
        let eac3 = FrameHeader::parse(&head).expect("the header");
        FrameHeader {
            syntax: if ac3 { Syntax::Ac3 } else { Syntax::Eac3 },
            stream_type: kind,
            substream_id: id,
            frame_bytes: bytes,
            sample_rate: rate,
            ..eac3
        }
    }

    fn ac3(bytes: usize) -> FrameHeader {
        syncframe(true, StreamType::Independent, 0, bytes, 48_000)
    }

    /// Frames of independent substream 0 and four dependent ones, each of
    /// 4096 bytes but the last.
    fn plus(last: usize) -> Vec<FrameHeader> {
        let mut frame = vec![syncframe(false, StreamType::Independent, 0, 4096, 48_000)];
        frame.extend((0..3).map(|id| syncframe(false, StreamType::Dependent, id, 4096, 48_000)));
        frame.push(syncframe(false, StreamType::Dependent, 3, last, 48_000));
        frame
    }

    /// What the frames, `channels` to the programme, make of a run that
    /// asks for the fit: the findings and the counter.
    fn required(frames: &[FrameHeader], channels: usize) -> (Vec<String>, u64) {
        let mut fit = DiscFit::default();
        for h in frames {
            fit.frame(h);
        }
        fit.channels = channels;
        let mut diag = Diag::default();
        fit.require(&mut diag);
        let said = diag
            .iter()
            .flat_map(|(rule, t)| {
                assert_eq!(rule, RuleId::DiscBdPrimary);
                t.listed.iter().map(|f| f.message.clone())
            })
            .collect();
        (said, fit.misses)
    }

    /// The sum of a frame stops at the top of `u64` rather than wrapping
    /// (review İ7b İ3): no stream comes near it, and none can make the rate
    /// it reads small.
    #[test]
    fn r11_p9_the_sum_of_a_frame_saturates() {
        let mut fit = DiscFit::default();
        fit.frame(&syncframe(false, StreamType::Independent, 0, 4096, 48_000));
        fit.open = Some(u64::MAX - 1);
        fit.frame(&syncframe(false, StreamType::Dependent, 0, 4096, 48_000));
        assert_eq!(fit.open, Some(u64::MAX));
    }

    #[test]
    fn dolby_digital_fits_to_640_kbit_s_and_5_1() {
        // 2560 bytes over 1536 samples at 48 kHz is 640 kbit/s
        let frames = [ac3(2560), ac3(1792), ac3(2560)];
        assert_eq!(required(&frames, 6), (vec![], 0));
        // a frame of AC-3 at 640 kbit/s is the most the syntax has; past it
        // the rate is the stream's (two syncframes in a frame's time here)
        let over = [ac3(2560), ac3(2562)];
        assert_eq!(
            required(&over, 6),
            (
                vec![
                    "BD no: Dolby Digital at 640 kbit/s in frame 1, above the 640 kbit/s of Figure 3-4"
                        .to_string()
                ],
                1
            )
        );
        assert_eq!(
            required(&frames, 7).0,
            ["BD no: Dolby Digital with 7 channels, above the 6 of Figure 3-4"]
        );
    }

    #[test]
    fn dolby_digital_plus_fits_to_4736_kbit_s_and_7_1() {
        // 18 944 bytes over 1536 samples at 48 kHz is 4736 kbit/s
        let at = |last| [plus(2560), plus(last), plus(2560)].concat();
        assert_eq!(required(&at(2560), 8), (vec![], 0));
        assert_eq!(
            required(&at(2562), 8),
            (
                vec![
                    "BD no: Dolby Digital Plus at 4736 kbit/s in frame 1, above the 4736 kbit/s of Figure 3-4"
                        .to_string()
                ],
                1
            )
        );
        assert_eq!(
            required(&at(2560), 9).0,
            ["BD no: Dolby Digital Plus with 9 channels, above the 8 of Figure 3-4"]
        );
        // an AC-3 syncframe in a stream of E-AC-3 ones is Dolby Digital Plus's
        let mixed = [vec![ac3(2560)], plus(2560)].concat();
        assert_eq!(required(&mixed, 8), (vec![], 0));
    }

    #[test]
    fn a_rate_other_than_48_khz_is_named_with_the_others() {
        let frames = [
            ac3(1792),
            syncframe(true, StreamType::Independent, 0, 1792, 44_100),
        ];
        assert_eq!(
            required(&frames, 7).0,
            [
                "BD no: Dolby Digital with 7 channels, above the 6 of Figure 3-4; a sample rate of 44100 Hz in frame 1, where Figure 3-4 has 48000 Hz"
            ]
        );
    }

    /// An AC-3 stream of `oadec-synth` at 44.1 kHz.
    fn at_44_1() -> Source {
        let recipe = oadec_synth::ac3_recipe::find_ac3("ac3-delta-44100").expect("the recipe");
        let stream = recipe.stream().expect("the recipe writes its stream").bytes;
        Source::memory("a stream", stream)
    }

    fn verify(source: &Source, require_disc: Vec<Disc>) -> Result<(Vec<(String, u64)>, bool)> {
        let options = VerifyOptions {
            require_disc,
            ..VerifyOptions::default()
        };
        let verified = crate::api::verify(source, &options)?;
        let json = verified.json().expect("the JSON").expect("a frame decoded");
        let rules = json["diagnostics"]["rules"].as_array().expect("rules");
        let found = rules
            .iter()
            .map(|r| {
                (
                    r["id"].as_str().unwrap_or("").to_string(),
                    r["count"].as_u64().unwrap_or(0),
                )
            })
            .collect();
        Ok((found, verified.clean()))
    }

    #[test]
    fn a_run_asks_for_blu_ray_and_has_it_or_not() {
        let fixture = |name: &str| {
            let path = format!(
                "{}/../oadec-eac3/tests/fixtures/{name}",
                env!("CARGO_MANIFEST_DIR")
            );
            Source::memory(name, std::fs::read(path).expect("the fixture"))
        };
        for name in [
            "ac3-20-coupled.ac3",
            "eac3-20-coupled.ec3",
            "eac3-71-tones.ec3",
        ] {
            let source = fixture(name);
            assert_eq!(
                verify(&source, vec![Disc::BluRay]).expect("a report"),
                (vec![], true),
                "{name}"
            );
            // the formats of TrueHD alone are refused
            for disc in [Disc::HdDvd, Disc::DvdAudio] {
                let refused = verify(&source, vec![Disc::BluRay, disc]).expect_err("refused");
                assert_eq!(
                    format!("{refused:#}"),
                    crate::api::DISC_OF_AC3_IS_BD,
                    "{name}"
                );
            }
        }
        // the channels are the programme's: 7.1 is eight
        let report = report_with(
            &fixture("eac3-71-tones.ec3"),
            &ReportOptions {
                require_bd: true,
                ..ReportOptions::default()
            },
        )
        .expect("a report");
        assert_eq!(report.pass.disc.channels, 8);
        // 44.1 kHz: no stream of a disc, and only a run that asks says so
        let source = at_44_1();
        let (said, clean) = verify(&source, vec![]).expect("a report");
        assert!(clean, "{said:?}");
        let (asked, failed) = verify(&source, vec![Disc::BluRay]).expect("a report");
        let more: Vec<_> = asked.iter().filter(|r| !said.contains(r)).collect();
        assert_eq!(more, [&("disc.bd_primary".to_string(), 1)]);
        assert!(!failed);
    }
}

/// `verify --require-profile` of a stream of the family: the secondary audio
/// of a Blu-ray Disc (`disc.bd_secondary`), the access units of ATSC A/52
/// Annex G (`profile.atsc`) and a CMAF track of TS 102 366 Annex J
/// (`profile.cmaf`).
#[cfg(test)]
mod r11_profile {
    use super::*;
    use crate::api::{Profile, VerifyOptions};
    use oadec_eac3::StreamType;

    /// A syncframe and its header.
    type Syncframe = (Vec<u8>, FrameHeader);

    /// A syncframe of independent substream 0 of `bytes` bytes, stereo,
    /// bsid 16, of `blocks` blocks (1, 2, 3 or 6), with convsync `sync`
    /// where it has fewer than six: its header and `bsi`, the rest zeros.
    fn opener(blocks: u8, sync: bool, bytes: usize) -> Syncframe {
        let numblkscod = match blocks {
            1 => 0,
            2 => 1,
            3 => 2,
            _ => 3,
        };
        let frmsiz = (bytes / 2 - 1) as u32;
        // syncword, strmtyp, substreamid, frmsiz, fscod, numblkscod, acmod,
        // lfeon, bsid, dialnorm, compre, mixmdate, infomdate
        let mut fields = vec![
            (0x0B77, 16),
            (0, 2),
            (0, 3),
            (frmsiz, 11),
            (0, 2),
            (numblkscod, 2),
            (2, 3),
            (0, 1),
            (16, 5),
            (31, 5),
            (0, 1),
            (0, 1),
            (0, 1),
        ];
        if blocks != 6 {
            fields.push((u32::from(sync), 1));
        }
        fields.push((0, 1)); // addbsie
        let mut frame = vec![0u8; bytes];
        let mut at = 0;
        for (value, width) in fields {
            for i in (0..width).rev() {
                if value >> i & 1 == 1 {
                    frame[at / 8] |= 0x80 >> (at % 8);
                }
                at += 1;
            }
        }
        let header = FrameHeader::parse(&frame).expect("the header");
        assert_eq!((header.blocks, header.frame_bytes), (blocks, bytes));
        (frame, header)
    }

    /// A syncframe of the substream `kind` and `id` of `blocks` blocks.
    fn other(kind: StreamType, id: u8, blocks: u8) -> Syncframe {
        let (frame, header) = opener(blocks, false, 200);
        let header = FrameHeader {
            stream_type: kind,
            substream_id: id,
            ..header
        };
        (frame, header)
    }

    fn dependent(blocks: u8) -> Syncframe {
        other(StreamType::Dependent, 0, blocks)
    }

    /// `units` access units of independent and dependent substream 0 of
    /// `blocks` blocks a syncframe, convsync set where each opens.
    fn units(blocks: u8, units: usize) -> Vec<Syncframe> {
        let mut frames = Vec::new();
        for _ in 0..units {
            for i in 0..6 / blocks {
                frames.push(opener(blocks, i == 0, 200));
                frames.push(dependent(blocks));
            }
        }
        frames
    }

    /// What the frames, `channels` to the programme, make of a run that
    /// asks for `profile`: the findings and the counter.
    fn judged(frames: &[Syncframe], profile: Profile, channels: usize) -> (Vec<String>, u64) {
        let mut fit = ProfileFit::default();
        let mut disc = DiscFit::default();
        for (bytes, header) in frames {
            disc.frame(header);
            fit.frame(bytes, header);
        }
        disc.channels = channels;
        let mut diag = Diag::default();
        fit.require(Profiles::NONE.with(profile), &mut disc, &mut diag);
        let said = diag
            .iter()
            .flat_map(|(rule, t)| {
                assert_eq!(rule, profile.rule());
                t.listed.iter().map(|f| f.message.clone())
            })
            .collect();
        (said, fit.misses[profile as usize])
    }

    /// The one finding of a run that asks for `profile`.
    fn said(frames: &[Syncframe], profile: Profile) -> String {
        let (said, misses) = judged(frames, profile, 2);
        assert_eq!((said.len(), misses), (1, 1), "{said:?}");
        said[0].clone()
    }

    #[test]
    fn profiles_are_named_on_the_command_line() {
        for profile in Profile::ALL {
            assert_eq!(Profile::from_id(profile.id()), Some(profile));
        }
        assert_eq!(Profile::from_id("bd"), None);
        let asked: Profiles = [Profile::Atsc, Profile::Cmaf].into_iter().collect();
        assert!(!asked.has(Profile::BdSecondary) && asked.has(Profile::Atsc));
        assert!(asked.has(Profile::Cmaf) && Profiles::NONE.is_empty());
    }

    #[test]
    fn six_blocks_of_every_substream_are_an_access_unit() {
        for blocks in [1, 2, 3, 6] {
            let frames = units(blocks, 3);
            for profile in [Profile::Atsc, Profile::Cmaf] {
                assert_eq!(
                    judged(&frames, profile, 2),
                    (vec![], 0),
                    "{blocks} {profile:?}"
                );
            }
        }
        // syncframes before the first convsync are in no access unit, and
        // the access unit the stream ends in is not judged; a CMAF track
        // begins with its first sample
        let mut frames = vec![opener(2, false, 200), dependent(2)];
        frames.extend(units(2, 2));
        frames.extend([opener(2, true, 200), dependent(2)]);
        assert_eq!(judged(&frames, Profile::Atsc, 2), (vec![], 0));
        assert_eq!(
            said(&frames, Profile::Cmaf),
            "CMAF no: 2 syncframes before the first sample opens, where J.1.4.1 has the track \
             begin with independent substream 0 and convsync 1"
        );
        // so does a stream that begins with a dependent syncframe of six
        let mut late = vec![dependent(6)];
        late.extend(units(6, 2));
        assert_eq!(judged(&late, Profile::Atsc, 2), (vec![], 0));
        assert_eq!(
            said(&late, Profile::Cmaf),
            "CMAF no: 1 syncframe before the first sample opens, where J.1.4.1 has the track \
             begin with independent substream 0 and convsync 1"
        );
    }

    #[test]
    fn independent_substream_1_is_in_the_access_unit_of_substream_0() {
        // two programmes of three blocks a syncframe, convsync set where an
        // access unit opens: independent substream 1 opens none
        let mut frames = Vec::new();
        for _ in 0..3 {
            for i in 0..2 {
                frames.push(opener(3, i == 0, 200));
                frames.push(other(StreamType::Independent, 1, 3));
            }
        }
        assert_eq!(judged(&frames, Profile::Atsc, 2), (vec![], 0));
        assert_eq!(judged(&frames, Profile::BdSecondary, 2), (vec![], 0));
        assert_eq!(
            said(&frames, Profile::Cmaf),
            "CMAF no: independent substream 1 in syncframe 1, where J.1.5.2.1 has independent \
             substream 0 and at most dependent substream 0"
        );
    }

    #[test]
    fn an_atsc_access_unit_opens_with_stream_type_0() {
        let converted: Vec<_> = units(6, 3)
            .into_iter()
            .map(|(frame, header)| match header.stream_type {
                StreamType::Independent => (
                    frame,
                    FrameHeader {
                        stream_type: StreamType::Converted,
                        ..header
                    },
                ),
                _ => (frame, header),
            })
            .collect();
        assert_eq!(
            said(&converted, Profile::Atsc),
            "ATSC no: access unit 0 opens at syncframe 0 of stream type 2, where G.3.3 has \
             stream type 0"
        );
        // Annex G is of E-AC-3: an AC-3 stream is not judged by the profile
        let ac3: Vec<_> = (0..4)
            .map(|_| {
                let (frame, header) = opener(6, false, 200);
                (
                    frame,
                    FrameHeader {
                        syntax: Syntax::Ac3,
                        ..header
                    },
                )
            })
            .collect();
        assert_eq!(judged(&ac3, Profile::Atsc, 2), (vec![], 0));
    }

    #[test]
    fn an_access_unit_opens_with_convsync() {
        let mut frames = units(2, 3);
        // the second access unit opens at syncframe 6: a CMAF sample opens
        // with convsync, and an ATSC access unit need not, a PES payload
        // holding more than one
        frames[6] = opener(2, false, 200);
        assert_eq!(judged(&frames, Profile::Atsc, 2), (vec![], 0));
        assert_eq!(
            said(&frames, Profile::Cmaf),
            "CMAF no: access unit 1 opens at syncframe 6 with convsync 0, where J.1.4.1 has it 1"
        );
        // convsync at every third access unit, as the PES payloads of three
        // would have it: the units are counted on from the first
        let mut thirds = units(2, 6);
        for (i, frame) in thirds.iter_mut().enumerate() {
            if i % 2 == 0 && i % 18 != 0 {
                *frame = opener(2, false, 200);
            }
        }
        assert_eq!(judged(&thirds, Profile::Atsc, 2), (vec![], 0));
        let mut short = thirds.clone();
        // a dependent frame lost in access unit 4
        short.remove(25);
        assert!(
            said(&short, Profile::Atsc)
                .starts_with("ATSC no: access unit 4 has 4 blocks of dependent substream 0"),
            "{}",
            said(&short, Profile::Atsc)
        );
        // not one syncframe opens an access unit
        let never: Vec<_> = (0..9).map(|_| opener(2, false, 200)).collect();
        assert_eq!(
            said(&never, Profile::Atsc),
            "ATSC no: no access unit opens: no syncframe of independent substream 0 has six \
             blocks or convsync 1"
        );
    }

    /// `convsync` 1 inside an access unit is told, under both profiles.
    #[test]
    fn r12_p5_convsync_inside_an_access_unit_is_told() {
        let mut frames = units(2, 3);
        // the second syncframe of independent substream 0 in access unit 1
        frames[8] = opener(2, true, 200);
        let why = "access unit 1 has 2 blocks of independent substream 0 where syncframe 8 \
                   begins the next with convsync 1, and G.3.3 and F.2 have six of every substream";
        for profile in [Profile::Atsc, Profile::Cmaf] {
            let said = said(&frames, profile);
            assert!(said.contains(why), "{said}");
        }
        // of one block a syncframe, at the last of the six
        let mut ones = units(1, 2);
        ones[10] = opener(1, true, 200);
        assert!(said(&ones, Profile::Atsc).contains(
            "access unit 0 has 5 blocks of independent substream 0 where syncframe 10 begins"
        ));
    }

    /// After a loss the access units are counted from the next `convsync`:
    /// the units after it are whole, and nothing is said of them.
    #[test]
    fn r12_p5_the_count_aligns_at_the_next_convsync_after_a_loss() {
        // a syncframe of independent substream 0 lost in access unit 1 and
        // its dependent one kept
        let mut frames = units(1, 4);
        frames.remove(12 + 4);
        assert_eq!(
            said(&frames, Profile::Atsc),
            "ATSC no: access unit 1 has 5 blocks of independent substream 0 where syncframe 23 \
             begins the next with convsync 1, and G.3.3 and F.2 have six of every substream"
        );
        // and a CMAF track has no more to say: no sample after it opens
        // with convsync 0, and no set of substreams differs
        assert_eq!(
            said(&frames, Profile::Cmaf),
            "CMAF no: access unit 1 has 5 blocks of independent substream 0 where syncframe 23 \
             begins the next with convsync 1, and G.3.3 and F.2 have six of every substream"
        );
        // the access units are numbered on from the one cut: a dependent
        // syncframe lost in the one after the next is told in its place
        let mut fit = ProfileFit::default();
        let mut later = units(1, 5);
        later.remove(3 * 12 + 1);
        later.remove(12 + 4);
        for (bytes, header) in &later {
            fit.frame(bytes, header);
        }
        assert_eq!(fit.unit_why.len(), 2, "{:?}", fit.unit_why);
        assert!(
            fit.unit_why[1]
                .1
                .starts_with("access unit 3 has 5 blocks of dependent substream 0"),
            "{:?}",
            fit.unit_why
        );
        // convsync at every third access unit, as an ATSC stream may have it:
        // the count aligns at the one after the loss
        let mut thirds = units(2, 9);
        for (i, frame) in thirds.iter_mut().enumerate() {
            if i % 2 == 0 && i % 18 != 0 {
                *frame = opener(2, false, 200);
            }
        }
        // both syncframes of two blocks lost in access unit 1
        thirds.drain(8..10);
        let mut fit = ProfileFit::default();
        for (bytes, header) in &thirds {
            fit.frame(bytes, header);
        }
        assert_eq!(
            fit.unit_why,
            [(
                "cut",
                "access unit 2 has 4 blocks of independent substream 0 where syncframe 16 \
                 begins the next with convsync 1, and G.3.3 and F.2 have six of every substream"
                    .to_string()
            )]
        );
        assert_eq!(fit.unit.as_ref().map(|(number, _)| *number), Some(8));
    }

    /// A syncframe of independent substream 1 may carry `convsync` too, and
    /// cuts nothing: the access units are those of independent substream 0.
    #[test]
    fn r12_p5_convsync_of_another_programme_cuts_nothing() {
        let mut frames = Vec::new();
        for _ in 0..3 {
            for i in 0..2 {
                frames.push(opener(3, i == 0, 200));
                let (bytes, header) = opener(3, true, 200);
                let header = FrameHeader {
                    substream_id: 1,
                    ..header
                };
                frames.push((bytes, header));
            }
        }
        assert_eq!(judged(&frames, Profile::Atsc, 2), (vec![], 0));
    }

    /// `units` access units of two programmes of three blocks a syncframe,
    /// each of an independent substream and its own dependent substream 0
    /// (E.2.3.1.2), the second's with an LFE channel.
    fn two_programmes(units: usize) -> Vec<Syncframe> {
        let mut frames = Vec::new();
        for _ in 0..units {
            for i in 0..2 {
                frames.push(opener(3, i == 0, 200));
                frames.push(dependent(3));
                frames.push(other(StreamType::Independent, 1, 3));
                let (bytes, header) = dependent(3);
                frames.push((
                    bytes,
                    FrameHeader {
                        lfeon: true,
                        ..header
                    },
                ));
            }
        }
        frames
    }

    /// A dependent substream is of the independent one it follows: dependent
    /// substream 0 of each of two programmes is a substream of its own.
    #[test]
    fn r12_p5_each_programme_has_its_own_dependent_substreams() {
        let frames = two_programmes(3);
        assert_eq!(judged(&frames, Profile::Atsc, 2), (vec![], 0));
        // a CMAF track has one programme, and nothing else is wrong with
        // this one: the parameters of neither dependent substream change
        assert_eq!(
            said(&frames, Profile::Cmaf),
            "CMAF no: independent substream 1 in syncframe 2, where J.1.5.2.1 has independent \
             substream 0 and at most dependent substream 0"
        );
    }

    /// A syncframe lost of a dependent substream is told of the programme it
    /// is of.
    #[test]
    fn r12_p5_a_loss_is_told_of_the_dependent_substream_of_its_programme() {
        for (lost, whose) in [
            (9, "dependent substream 0"),
            (11, "dependent substream 0 of independent substream 1"),
        ] {
            let mut frames = two_programmes(3);
            frames.remove(lost);
            assert_eq!(
                said(&frames, Profile::Atsc),
                format!(
                    "ATSC no: access unit 1 has 3 blocks of {whose}, where G.3.3 and F.2 have \
                     six of every substream"
                )
            );
        }
        // one programme's dependent substream gone from an access unit is
        // one substream fewer, the other's being there or not
        let mut frames = two_programmes(3);
        frames.remove(15);
        frames.remove(11);
        assert!(
            said(&frames, Profile::Cmaf).contains(
                "access unit 1 has 3 substreams and the first one 4, where F.1 keeps their number"
            ),
            "{}",
            said(&frames, Profile::Cmaf)
        );
    }

    #[test]
    fn every_substream_has_six_blocks_in_an_access_unit() {
        let mut frames = units(2, 3);
        // the dependent substream of the first access unit has four
        frames.remove(5);
        assert_eq!(
            said(&frames, Profile::Atsc),
            "ATSC no: access unit 0 has 4 blocks of dependent substream 0, where G.3.3 and F.2 \
             have six of every substream"
        );
    }

    #[test]
    fn a_cmaf_track_is_one_programme_of_constant_parameters() {
        let cmaf = |frames: &[Syncframe]| said(frames, Profile::Cmaf);
        let base = units(6, 3);
        let with = |at: usize, frame: Syncframe| {
            let mut frames = base.clone();
            frames.insert(at, frame);
            frames
        };
        let changed = |at: usize, change: &dyn Fn(&mut FrameHeader)| {
            let mut frames = base.clone();
            change(&mut frames[at].1);
            frames
        };
        // J.1.5.2.1: stream type 2, and substreams other than 0
        assert!(
            cmaf(&changed(2, &|h| h.stream_type = StreamType::Converted))
                .contains("syncframe 2 is of stream type 2, which J.1.5.2.1 does not allow")
        );
        assert!(
            cmaf(&with(2, other(StreamType::Dependent, 1, 6))).starts_with(
                "CMAF no: dependent substream 1 in syncframe 2, where J.1.5.2.1 has \
                 independent substream 0 and at most dependent substream 0"
            )
        );
        // J.1.5.1: acmod 0
        assert!(
            cmaf(&changed(3, &|h| h.acmod = 0))
                .starts_with("CMAF no: acmod 0 in syncframe 3, which J.1.5.1 does not allow")
        );
        // J.1.5.2.1: one numblkscod
        assert!(cmaf(&changed(3, &|h| h.blocks = 3)).contains(
            "3 blocks of dependent substream 0 in syncframe 3 and 6 of independent \
                 substream 0, where J.1.5.2.1 has one numblkscod"
        ));
        // F.1 and J.1.5.1: the parameters of a substream are constant
        assert_eq!(
            cmaf(&changed(4, &|h| h.lfeon = true)),
            "CMAF no: lfeon of independent substream 0 goes from 0 to 1 in syncframe 4, \
             where F.1 and J.1.5.1 keep it"
        );
        // and the sample rate, mid-stream
        assert_eq!(
            cmaf(&changed(4, &|h| h.sample_rate = 44_100)),
            "CMAF no: the sample rate of independent substream 0 goes from 48000 to 44100 in \
             syncframe 4, where F.1 and J.1.5.1 keep it; a sample rate of 44100 Hz in frame 2, \
             where J.3 has 48000 Hz"
        );
        // and frmsizecod of an AC-3 stream
        let mut ac3: Vec<_> = (0..4)
            .map(|_| {
                let (frame, header) = opener(6, false, 200);
                (
                    frame,
                    FrameHeader {
                        syntax: Syntax::Ac3,
                        bsid: 8,
                        frmsizecod: Some(10),
                        ..header
                    },
                )
            })
            .collect();
        assert_eq!(judged(&ac3, Profile::Cmaf, 2), (vec![], 0));
        ac3[2].1.frmsizecod = Some(12);
        assert_eq!(
            cmaf(&ac3),
            "CMAF no: frmsizecod of independent substream 0 goes from 10 to 12 in syncframe 2, \
             where F.1 and J.1.5.1 keep it"
        );
        // F.1: so is the number of substreams
        let mut fewer = base.clone();
        fewer.remove(3);
        assert_eq!(
            cmaf(&fewer),
            "CMAF no: access unit 1 has 1 substreams and the first one 2, where F.1 keeps \
             their number"
        );
        // J.1.5.2.2 and J.1.5.2.3: bsid
        assert_eq!(
            cmaf(
                &base
                    .iter()
                    .cloned()
                    .map(|(frame, header)| match header.stream_type {
                        StreamType::Dependent => (frame, FrameHeader { bsid: 8, ..header }),
                        _ => (frame, header),
                    })
                    .collect::<Vec<_>>()
            ),
            "CMAF no: bsid 8 of dependent substream 0, where J.1.5.2.3 has 16"
        );
        let alone: Vec<_> = (0..4)
            .map(|_| {
                let (frame, header) = opener(6, false, 200);
                (frame, FrameHeader { bsid: 6, ..header })
            })
            .collect();
        assert_eq!(
            cmaf(&alone),
            "CMAF no: bsid 6 of independent substream 0 alone, where J.1.5.2.2 has 16"
        );
        // an AC-3 core is independent substream 0 with a dependent one
        let core: Vec<_> = base
            .iter()
            .cloned()
            .map(|(frame, header)| match header.stream_type {
                StreamType::Independent => (
                    frame,
                    FrameHeader {
                        syntax: Syntax::Ac3,
                        bsid: 8,
                        ..header
                    },
                ),
                _ => (frame, header),
            })
            .collect();
        assert_eq!(judged(&core, Profile::Cmaf, 2), (vec![], 0));
        // J.3: 48 kHz, to 3024 kbit/s
        let fast = changed(2, &|h| h.frame_bytes = 12_288 - 200);
        assert_eq!(
            cmaf(&fast),
            "CMAF no: 3072 kbit/s in frame 1, above the 3024 kbit/s of J.3"
        );
        let slow: Vec<_> = base
            .iter()
            .cloned()
            .map(|(frame, header)| {
                (
                    frame,
                    FrameHeader {
                        sample_rate: 44_100,
                        ..header
                    },
                )
            })
            .collect();
        assert_eq!(
            cmaf(&slow),
            "CMAF no: a sample rate of 44100 Hz in frame 0, where J.3 has 48000 Hz"
        );
    }

    #[test]
    fn bsmod_and_chanmap_are_constant_where_carried() {
        assert_eq!(judged(&units(6, 3), Profile::BdSecondary, 6), (vec![], 0));
        let mut fit = ProfileFit::default();
        let dependent = (StreamType::Dependent as u8, 0);
        fit.carried(dependent, 0, None, Some(0x0200));
        // a frame that carries no bsmod changes nothing
        fit.carried(dependent, 1, Some(1), Some(0x0200));
        fit.carried(dependent, 2, None, Some(0x0200));
        fit.carried(dependent, 3, Some(1), Some(0x0200));
        assert!(fit.cmaf_why.is_empty(), "{:?}", fit.cmaf_why);
        fit.carried(dependent, 4, Some(1), Some(0x0400));
        fit.carried(dependent, 5, Some(2), Some(0x0400));
        let why: Vec<_> = fit.cmaf_why.iter().map(|(_, w)| w.as_str()).collect();
        assert_eq!(
            why,
            [
                "chanmap of dependent substream 0 goes from 512 to 1024 in frame 4, where J.1.5.1 \
              keeps it"
            ]
        );
    }

    #[test]
    fn bd_secondary_audio_is_dolby_digital_plus_to_256_kbit_s_and_5_1() {
        let at =
            |bytes: usize| -> Vec<Syncframe> { (0..3).map(|_| opener(6, false, bytes)).collect() };
        // 1024 bytes over 1536 samples at 48 kHz is 256 kbit/s
        assert_eq!(judged(&at(1024), Profile::BdSecondary, 6), (vec![], 0));
        assert_eq!(
            judged(&at(1026), Profile::BdSecondary, 7).0,
            [
                "BD secondary audio no: 256 kbit/s in frame 0, above the 256 kbit/s of Figure \
                 3-5; 7 channels, above the 6 of Figure 3-5"
            ]
        );
        let ac3: Vec<_> = at(1024)
            .into_iter()
            .map(|(frame, header)| {
                (
                    frame,
                    FrameHeader {
                        syntax: Syntax::Ac3,
                        sample_rate: 44_100,
                        ..header
                    },
                )
            })
            .collect();
        assert_eq!(
            judged(&ac3, Profile::BdSecondary, 2).0,
            [
                "BD secondary audio no: Dolby Digital, where Figure 3-5 has Dolby Digital Plus; \
                 a sample rate of 44100 Hz in frame 0, where Figure 3-5 has 48000 Hz"
            ]
        );
    }

    #[test]
    fn the_rate_of_a_frame_sums_the_rate_of_each_syncframe() {
        // F.6.2.2: 100 bytes of one block at 48 kHz are 150 kbit/s, and 200
        // bytes of six 50; the frame they are in is 200 kbit/s, not its
        // 300 bytes over the one block of the syncframe that opens it
        let (frame, header) = opener(1, true, 100);
        let frames = [
            (frame.clone(), header.clone()),
            other(StreamType::Independent, 1, 6),
            (frame, header),
        ];
        let mut disc = DiscFit::default();
        for (_, header) in &frames {
            disc.frame(header);
        }
        disc.close();
        assert_eq!(disc.peak, Some((200_000, 0)));
        assert_eq!(judged(&frames, Profile::BdSecondary, 2), (vec![], 0));
    }

    fn fixture(name: &str) -> Source {
        let path = format!(
            "{}/../oadec-eac3/tests/fixtures/{name}",
            env!("CARGO_MANIFEST_DIR")
        );
        Source::memory(name, std::fs::read(path).expect("the fixture"))
    }

    /// The rules a run that asks for `profiles` files, with their counts,
    /// and its verdict.
    fn verify(source: &Source, profiles: &[Profile]) -> Result<(Vec<(String, u64)>, bool)> {
        let options = VerifyOptions {
            require_profile: profiles.to_vec(),
            ..VerifyOptions::default()
        };
        let verified = crate::api::verify(source, &options)?;
        let json = verified.json().expect("the JSON").expect("a frame decoded");
        let rules = json["diagnostics"]["rules"].as_array().expect("rules");
        let found = rules
            .iter()
            .map(|r| {
                (
                    r["id"].as_str().unwrap_or("").to_string(),
                    r["count"].as_u64().unwrap_or(0),
                )
            })
            .collect();
        Ok((found, verified.clean()))
    }

    #[test]
    fn a_run_asks_for_a_profile_and_has_it_or_not() {
        for name in [
            "ac3-20-coupled.ac3",
            "eac3-20-coupled.ec3",
            "eac3-71-coupled.ec3",
            "eac3-71-tones.ec3",
        ] {
            let source = fixture(name);
            let (said, clean) = verify(&source, &[]).expect("a report");
            assert!(clean, "{name}: {said:?}");
            for profile in Profile::ALL {
                let (asked, fits) = verify(&source, &[profile]).expect("a report");
                let more: Vec<_> = asked.iter().filter(|r| !said.contains(r)).collect();
                // the access units and the track of every fixture are whole;
                // an AC-3 stream and 7.1 are no secondary audio of a disc
                let misfit = profile == Profile::BdSecondary
                    && (name.starts_with("ac3") || name.contains("71"));
                if misfit {
                    assert_eq!(more, [&("disc.bd_secondary".to_string(), 1)], "{name}");
                } else {
                    assert_eq!(more, Vec::<&(String, u64)>::new(), "{name} {profile:?}");
                }
                assert_eq!(fits, !misfit, "{name} {profile:?}");
            }
        }
        // what a decoded frame carries of its substreams is followed: the
        // dependent substream of 7.1 and its channel map
        let report = report_with(&fixture("eac3-71-tones.ec3"), &ReportOptions::default())
            .expect("a report");
        let dependent = (StreamType::Dependent as u8, 0);
        assert!(
            report
                .pass
                .profile
                .coded
                .iter()
                .any(|(key, _, chanmap)| *key == dependent && chanmap.is_some()),
            "{:?}",
            report.pass.profile.coded
        );
        // and every syncframe the walk reads, in access units of both
        // substreams
        let p = &report.pass;
        assert_eq!(p.profile.syncframes, p.independent + p.dependent);
        assert_eq!(
            p.profile.first_set,
            Some(vec![
                (0, (StreamType::Independent as u8, 0)),
                (0, dependent)
            ])
        );
    }

    /// A frame that will not decode, silence in its place, says nothing of
    /// the parameters J.1.5.1 keeps: what its `bsi` reads as is of a damaged
    /// frame. Frame 5 of the fixture is given another bsmod. Where it
    /// decodes, its checksum right, the stream changes its bsmod and is no
    /// CMAF track; where its audio is damaged too, the run has its errors
    /// and none of the profile.
    #[test]
    fn r11_p7_a_concealed_frame_says_nothing_of_the_coded_parameters() {
        const N: usize = 5;
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../oadec-eac3/tests/fixtures/ac3-20-coupled.ac3"
        );
        let whole = std::fs::read(path).expect("the fixture");
        let bytes = FrameHeader::parse(&whole).expect("a frame").frame_bytes;
        let with = |damaged: bool| {
            let mut stream = whole.clone();
            let frame = &mut stream[N * bytes..(N + 1) * bytes];
            // bsid and bsmod share the sixth byte of an AC-3 syncframe
            assert_eq!(frame[5], 8 << 3, "bsid 8, bsmod 0");
            frame[5] |= 1;
            if damaged {
                frame[bytes / 4..bytes - 2].fill(0xFF);
            }
            oadec_eac3::repair::fix_crcs(frame).expect("a whole syncframe");
            Source::memory("a stream", stream)
        };
        for (damaged, concealed, misses) in [(false, 0, 1), (true, 1, 0)] {
            let source = with(damaged);
            let report = report_with(&source, &ReportOptions::default()).expect("a report");
            assert_eq!(report.pass.concealed, concealed, "damaged {damaged}");
            let (rules, _) = verify(&source, &[Profile::Cmaf]).expect("a report");
            let cmaf = rules
                .iter()
                .find(|(id, _)| id == "profile.cmaf")
                .map_or(0, |(_, count)| *count);
            assert_eq!(cmaf, misses, "damaged {damaged}: {rules:?}");
        }
    }

    #[test]
    fn a_truehd_stream_refuses_a_profile() {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../oadec-cli/tests/fixtures/authored-scene.mlp"
        );
        let source = Source::memory("a stream", std::fs::read(path).expect("the fixture"));
        let refused = verify(&source, &[Profile::Cmaf]).expect_err("refused");
        assert_eq!(format!("{refused:#}"), crate::api::PROFILE_IS_AC3);
    }

    /// The first problem of a stream whose sampling frequency changes is that
    /// of its first part that has one, of either kind.
    #[test]
    fn r21_p10_the_first_problems_of_two_parts_are_the_earlier() {
        let part = |change: Option<&str>, other: Option<&str>| oadec_eac3::ProgramStats {
            first_error: change.or(other).map(str::to_string),
            first_error_beside_changes: other.map(str::to_string),
            ..Default::default()
        };
        let mut all = part(Some("a change"), None);
        for more in [part(None, Some("one")), part(None, Some("two"))] {
            add_stats(&mut all, &more);
        }
        assert_eq!(all.first_error.as_deref(), Some("a change"));
        assert_eq!(all.first_error_beside_changes.as_deref(), Some("one"));
    }
}

//! Access-unit extraction from a raw TrueHD byte stream.
//!
//! The extractor locks onto the first major sync whose CRC verifies, then walks the
//! stream by the length field of every access-unit header. Whenever a header looks
//! wrong (zero length, failed nibble parity, a major sync whose CRC fails) it drops
//! bytes until the next verified major sync and reports how many were skipped.
//! Where the stream ends before the length of its last header is reached, that
//! unit is one the stream was cut in, unless a whole unit with a verified major
//! sync lies in the bytes left: then the length is what is wrong.
//!
//! Once locked, only the sync pattern of the stream's own format is a major sync.
//! The pattern of the other format is four bytes like any other: met at the
//! start of a unit it leaves the unit a minor-sync one for the parity to judge,
//! and met while hunting for sync it is skipped and counted. It used to end the
//! whole run, so a damaged region of a TrueHD stream that happened to hold the
//! DVD-Audio pattern turned a recoverable fault into exit 2.

use crate::au::AuHeader;
use crate::error::Result;
use crate::presentation::MAX_PRESENTATIONS;
use crate::sync::MajorSync;

/// Bytes handed to the caller: one access unit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unit {
    /// Byte offset of the access unit in the stream.
    pub offset: u64,
    /// The access unit bytes (exactly `access_unit_length` words).
    pub bytes: Vec<u8>,
    /// The access unit carries a major sync.
    pub has_major_sync: bool,
    /// Sync was (re)acquired at this access unit.
    pub resynced: bool,
    /// What the extractor passed over between the previous unit and this one.
    pub gap_before: Option<Gap>,
}

/// Bytes the extractor passed over between two access units: where the
/// damage it recovered from is.
///
/// The extractor counts what it skips over the whole stream; a gap says where
/// each run of it was, so a report can point at the place rather than give a
/// total. Summed over every unit and [`Extractor::take_gap`], the fields equal
/// the matching [`ExtractStats`] counters.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Gap {
    /// Stream offset of the first byte passed over.
    pub offset: u64,
    /// Bytes skipped.
    pub bytes: u64,
    /// Major syncs among them whose CRC-16 failed.
    pub major_sync_crc_failures: u64,
    /// Sync patterns of the other format among them.
    pub foreign_syncs: u64,
    /// Times sync was found again after it was lost here.
    pub resyncs: u64,
}

/// title-068 statistics.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ExtractStats {
    /// Access units returned.
    pub units: u64,
    /// Access units carrying a major sync.
    pub major_syncs: u64,
    /// Times sync was lost and re-acquired (the initial lock does not count).
    pub resyncs: u64,
    /// Bytes skipped while searching for sync.
    pub skipped_bytes: u64,
    /// Major syncs whose CRC-16 failed.
    pub major_sync_crc_failures: u64,
    /// Sync patterns of the other format (DVD-Audio FBB inside a TrueHD stream)
    /// met and passed over: never a fault by itself, the damage that exposed
    /// them is counted where it is found.
    pub foreign_syncs: u64,
}

/// The bytes of a stream that are at hand, for a [`Framer`] to find units in.
#[derive(Debug)]
pub struct Window<'a> {
    /// The bytes.
    pub buf: &'a [u8],
    /// Stream offset of `buf[0]`.
    pub base: u64,
    /// Read position within `buf`.
    pub pos: usize,
    /// What is counted along the way.
    pub stats: &'a mut ExtractStats,
}

impl Window<'_> {
    /// Bytes not yet consumed.
    const fn pending(&self) -> usize {
        self.buf.len() - self.pos
    }

    fn find_sync(&self, from: usize) -> Option<usize> {
        let hay = &self.buf[from..];
        hay.windows(4)
            .position(|w| w == [0xF8, 0x72, 0x6F, 0xBA] || w == [0xF8, 0x72, 0x6F, 0xBB])
            .map(|i| from + i)
    }
}

/// An access unit a [`Framer`] found.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Frame {
    /// Where it is in the bytes at hand.
    pub range: std::ops::Range<usize>,
    /// See [`Unit::has_major_sync`].
    pub has_major_sync: bool,
}

/// Finds the access units of a stream in bytes that are somebody else's: what
/// an [`Extractor`] goes by, without a copy of them.
#[derive(Debug, Default)]
pub struct Framer {
    locked: bool,
    /// The last major sync that verified.
    sync: Option<MajorSync>,
    ever_locked: bool,
    /// The sync pattern of the stream, from the first major sync locked onto.
    format_sync: Option<u32>,
    /// What has been passed over since the last unit an [`Extractor`] handed
    /// out.
    gap: Option<Gap>,
    /// Sync was found again since that unit: the next one is
    /// where, however many reads it takes to arrive.
    resync_pending: bool,
}

/// Streaming access-unit extractor.
#[derive(Debug, Default)]
pub struct Extractor {
    buf: Vec<u8>,
    /// Stream offset of `buf[0]`.
    base: u64,
    /// Read position within `buf`.
    pos: usize,
    framer: Framer,
    /// Statistics so far.
    pub stats: ExtractStats,
}

/// Bytes needed at a candidate major sync before it can be parsed (the largest
/// possible major sync is 28 + 32 bytes).
const MAJOR_SYNC_PROBE: usize = 64;

/// Whether a major sync can be locked onto: its CRC holds, and it states a
/// number of substreams there are presentations for.
fn is_usable(sync: &MajorSync) -> bool {
    sync.crc_ok && (1..=MAX_PRESENTATIONS).contains(&usize::from(sync.substreams))
}

/// Checks the nibble parity of the header plus directory of the unit `au`.
fn header_parity_ok(au: &[u8], major_sync_len: usize, substreams: u8) -> bool {
    let mut parity = oadec_bits::xor_bytes(&au[..4]);
    let directory = au.get(4 + major_sync_len..).unwrap_or_default();
    let mut words = directory.as_chunks::<2>().0.iter();
    for _ in 0..substreams {
        let Some([first, second]) = words.next() else {
            return false;
        };
        parity ^= first ^ second;
        if first & 0x80 != 0 {
            let Some([third, fourth]) = words.next() else {
                return false;
            };
            parity ^= third ^ fourth;
        }
    }
    oadec_bits::fold_nibble(parity) == 0xF
}

impl Framer {
    /// The bytes the last search left are the beginning of a unit, of which
    /// the rest is to come: it is not known yet whether it is a good one.
    #[must_use]
    pub const fn is_locked(&self) -> bool {
        self.locked
    }

    /// The major sync in force for the last unit handed out.
    #[must_use]
    pub const fn major_sync(&self) -> Option<&MajorSync> {
        self.sync.as_ref()
    }

    /// The gap being built, opened at the current position if there is none.
    fn gap_here(&mut self, at: &Window<'_>) -> &mut Gap {
        let offset = at.base + at.pos as u64;
        self.gap.get_or_insert(Gap {
            offset,
            ..Gap::default()
        })
    }

    fn note_crc_failure(&mut self, at: &mut Window<'_>) {
        at.stats.major_sync_crc_failures += 1;
        self.gap_here(at).major_sync_crc_failures += 1;
    }

    fn note_foreign_in_gap(&mut self, at: &Window<'_>) {
        self.gap_here(at).foreign_syncs += 1;
    }

    fn skip_to(&mut self, at: &mut Window<'_>, new_pos: usize) {
        if new_pos > at.pos {
            let n = (new_pos - at.pos) as u64;
            at.stats.skipped_bytes += n;
            self.gap_here(at).bytes += n;
            at.pos = new_pos;
        }
    }

    /// Searches for a verified major sync from the current position. Returns `true`
    /// when locked, `false` when more data is needed.
    fn acquire(&mut self, at: &mut Window<'_>, at_end: bool) -> Result<bool> {
        loop {
            let Some(sync_at) = at.find_sync(at.pos) else {
                // keep the last seven bytes: a pattern might straddle the next push
                let keep_from = at.buf.len().saturating_sub(7).max(at.pos);
                self.skip_to(at, keep_from);
                return Ok(false);
            };
            // A major sync sits four bytes into its unit. One nearer than
            // that to where the search starts has no unit to give: the
            // stream begins inside its header, or it is the major sync of
            // the unit just refused, whose first byte the search has passed.
            // It is still met and counted for what it is, here and nowhere
            // else, but it is not locked onto: locking onto the second kind
            // a byte late read a header out of the middle of the real one.
            let unit_at = sync_at.checked_sub(4).filter(|&unit| unit >= at.pos);
            if at.buf.len() - sync_at < MAJOR_SYNC_PROBE && !at_end {
                if let Some(unit_at) = unit_at {
                    self.skip_to(at, unit_at);
                }
                return Ok(false);
            }
            let pattern = u32::from_be_bytes([
                at.buf[sync_at],
                at.buf[sync_at + 1],
                at.buf[sync_at + 2],
                at.buf[sync_at + 3],
            ]);
            if self.format_sync.is_some_and(|f| f != pattern) {
                // the other format's pattern inside a stream locked on one:
                // four bytes met by chance, whatever follows them
                at.stats.foreign_syncs += 1;
                self.note_foreign_in_gap(at);
                self.skip_to(at, sync_at + 1);
                continue;
            }
            match (MajorSync::parse(&at.buf[sync_at..]), unit_at) {
                (Ok(ms), Some(unit_at)) if is_usable(&ms) => {
                    self.skip_to(at, unit_at);
                    self.locked = true;
                    self.sync = Some(ms);
                    // the first verified major sync names the format, TrueHD
                    // (FBA) or DVD-Audio (FBB), for the rest of the stream
                    self.format_sync = Some(pattern);
                    return Ok(true);
                }
                // it verifies, and its unit begins before the search does, or
                // it states substreams no stream has
                (Ok(ms), _) if ms.crc_ok => self.skip_to(at, sync_at + 1),
                (Ok(_), _) => {
                    self.note_crc_failure(at);
                    self.skip_to(at, sync_at + 1);
                }
                (Err(_), _) => self.skip_to(at, sync_at + 1),
            }
        }
    }

    /// Whether a whole access unit with a verified major sync begins in the
    /// bytes behind the unit at the current position.
    fn a_unit_follows(&self, at: &Window<'_>) -> bool {
        let mut from = at.pos + 5;
        while from < at.buf.len()
            && let Some(sync_at) = at.find_sync(from)
        {
            from = sync_at + 1;
            let unit = &at.buf[sync_at - 4..];
            if MajorSync::pattern_at(&unit[4..]) == self.format_sync
                && let Ok(header) = AuHeader::parse(unit)
                && let Some(unit) = unit.get(..header.length_bytes())
                && let Some(Ok(sync)) = unit.get(4..).map(MajorSync::parse)
                && is_usable(&sync)
                && header_parity_ok(unit, sync.len_bytes, sync.substreams)
            {
                return true;
            }
        }
        false
    }

    /// The next access unit of the bytes at hand, whose position it moves
    /// past it; `Ok(None)` when more data is needed, or, `at_end` of the
    /// stream, when there is none. What it leaves is to be there again the
    /// next time, ahead of more.
    #[inline]
    pub fn next_frame(&mut self, at: &mut Window<'_>, at_end: bool) -> Result<Option<Frame>> {
        loop {
            if !self.locked {
                if !self.acquire(at, at_end)? {
                    return Ok(None);
                }
                if self.ever_locked {
                    // kept across calls: the unit sync was found at may not
                    // have all arrived yet
                    self.resync_pending = true;
                    at.stats.resyncs += 1;
                    self.gap_here(at).resyncs += 1;
                }
                self.ever_locked = true;
            }
            if at.pending() < 4 {
                return Ok(None);
            }
            let header = AuHeader::parse(&at.buf[at.pos..])?;
            let len = header.length_bytes();
            if len < 4 {
                self.locked = false;
                self.skip_to(at, at.pos + 1);
                continue;
            }
            if at.pending() < len {
                if at_end && self.a_unit_follows(at) {
                    self.locked = false;
                    self.skip_to(at, at.pos + 1);
                    continue;
                }
                return Ok(None);
            }
            let start = at.pos;
            let mut major_sync_len = 0;
            let pattern = MajorSync::pattern_at(&at.buf[start + 4..]);
            let has_major_sync = pattern.is_some() && pattern == self.format_sync;
            let foreign = pattern.is_some() && !has_major_sync;
            // A unit refused here is passed over by the search for sync,
            // which starts a byte on and meets the pattern this unit holds
            // three bytes later. What the pattern is, a major sync whose CRC
            // fails or the other format's, is counted there, once; counting
            // it here as well counted it twice.
            if has_major_sync {
                match MajorSync::parse(&at.buf[start + 4..start + len]) {
                    Ok(ms) if is_usable(&ms) => {
                        major_sync_len = ms.len_bytes;
                        self.sync = Some(ms);
                    }
                    _ => {
                        self.locked = false;
                        self.skip_to(at, start + 1);
                        continue;
                    }
                }
            }
            let au = &at.buf[start..start + len];
            if !self
                .sync
                .as_ref()
                .is_some_and(|of| header_parity_ok(au, major_sync_len, of.substreams))
            {
                self.locked = false;
                self.skip_to(at, start + 1);
                continue;
            }
            at.pos = start + len;
            at.stats.units += 1;
            if has_major_sync {
                at.stats.major_syncs += 1;
            }
            if foreign {
                // valid framing that spells the other pattern: delivered
                at.stats.foreign_syncs += 1;
            }
            return Ok(Some(Frame {
                range: start..start + len,
                has_major_sync,
            }));
        }
    }
}

impl Extractor {
    /// Creates an empty extractor.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// What has been passed over since the last unit handed out, if anything:
    /// after [`Extractor::finish`], the damage at the end of the stream that
    /// no unit followed.
    pub fn take_gap(&mut self) -> Option<Gap> {
        self.framer.gap.take()
    }

    /// Appends stream bytes.
    pub fn push(&mut self, data: &[u8]) {
        if self.pos > 0 && self.pos >= self.buf.len() / 2 {
            self.buf.drain(..self.pos);
            self.base += self.pos as u64;
            self.pos = 0;
        }
        self.buf.extend_from_slice(data);
    }

    /// Bytes buffered but not yet consumed.
    #[must_use]
    pub fn pending(&self) -> usize {
        self.buf.len() - self.pos
    }

    /// Stream offset of the next byte to be consumed.
    #[must_use]
    pub fn position(&self) -> u64 {
        self.base + self.pos as u64
    }

    /// Returns the next access unit, or `Ok(None)` when more data is needed.
    pub fn next_unit(&mut self) -> Result<Option<Unit>> {
        self.next_unit_inner(false)
    }

    fn next_unit_inner(&mut self, at_end: bool) -> Result<Option<Unit>> {
        let mut at = Window {
            buf: &self.buf,
            base: self.base,
            pos: self.pos,
            stats: &mut self.stats,
        };
        let found = self.framer.next_frame(&mut at, at_end);
        self.pos = at.pos;
        Ok(found?.map(|frame| Unit {
            offset: self.base + frame.range.start as u64,
            bytes: self.buf[frame.range].to_vec(),
            has_major_sync: frame.has_major_sync,
            resynced: std::mem::take(&mut self.framer.resync_pending),
            gap_before: self.framer.gap.take(),
        }))
    }

    /// Flushes at end of stream: returns any complete units still buffered, then the
    /// number of trailing bytes that did not form an access unit.
    pub fn finish(&mut self) -> Result<(Vec<Unit>, u64)> {
        let mut units = Vec::new();
        let trailing = self.finish_with(|unit| units.push(unit))?;
        Ok((units, trailing))
    }

    /// [`Extractor::finish`], where each unit is handed to `on_unit` and none
    /// is kept.
    pub fn finish_with(&mut self, mut on_unit: impl FnMut(Unit)) -> Result<u64> {
        while let Some(unit) = self.next_unit_inner(true)? {
            on_unit(unit);
        }
        Ok(self.pending() as u64)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sync::SYNC_FBB;
    use crate::testutil::{atmos_major_sync, build_au, fbb_major_sync, fbb_pattern_minor_unit};

    fn stream() -> (Vec<u8>, Vec<Vec<u8>>) {
        let ms = atmos_major_sync();
        let seg = [0x5Au8; 4];
        let au1 = build_au(Some(&ms), &[&seg, &seg, &seg, &seg], &[], 0x0100);
        let au2 = build_au(None, &[&seg, &seg, &seg, &seg], &[], 0x0128);
        let au3 = build_au(None, &[&seg, &seg, &seg, &seg], &[0, 0], 0x0150);
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&au1);
        bytes.extend_from_slice(&au2);
        bytes.extend_from_slice(&au3);
        (bytes, vec![au1, au2, au3])
    }

    #[test]
    fn extracts_units_across_pushes_and_skips_leading_garbage() {
        let (bytes, units) = stream();
        let mut data = vec![0x00u8, 0xF8, 0x72, 0x11]; // garbage, incl. a partial pattern
        data.extend_from_slice(&bytes);
        let mut ex = Extractor::new();
        let mut got = Vec::new();
        for chunk in data.chunks(7) {
            ex.push(chunk);
            while let Some(u) = ex.next_unit().unwrap() {
                got.push(u);
            }
        }
        let (rest, trailing) = ex.finish().unwrap();
        got.extend(rest);
        assert_eq!(trailing, 0);
        assert_eq!(got.len(), 3);
        assert_eq!(got[0].offset, 4);
        assert!(got[0].has_major_sync);
        assert!(!got[0].resynced);
        assert_eq!(got[0].bytes, units[0]);
        assert_eq!(got[1].bytes, units[1]);
        assert_eq!(got[2].bytes, units[2]);
        assert_eq!(ex.stats.units, 3);
        assert_eq!(ex.stats.major_syncs, 1);
        assert_eq!(ex.stats.skipped_bytes, 4);
        assert_eq!(ex.stats.resyncs, 0);
    }

    #[test]
    fn resyncs_after_a_corrupted_unit() {
        let (bytes, units) = stream();
        // corrupt the second unit's header so its parity fails, then append a fresh
        // major-sync unit to resync on
        let mut data = bytes.clone();
        let off = units[0].len();
        data[off + 3] ^= 0x01; // flipping a whole byte would leave the folded nibble parity intact
        data.extend_from_slice(&units[0]);
        let mut ex = Extractor::new();
        ex.push(&data);
        let mut got = Vec::new();
        while let Some(u) = ex.next_unit().unwrap() {
            got.push(u);
        }
        let (rest, trailing) = ex.finish().unwrap();
        got.extend(rest);
        assert_eq!(trailing, 0);
        assert_eq!(got.len(), 2);
        assert!(got[1].resynced);
        assert_eq!(got[1].offset, bytes.len() as u64);
        assert_eq!(ex.stats.resyncs, 1);
        assert_eq!(
            ex.stats.skipped_bytes,
            (units[1].len() + units[2].len()) as u64
        );
    }

    #[test]
    fn a_gap_says_where_the_skipped_bytes_were_and_adds_up_to_the_totals() {
        let (bytes, units) = stream();
        let mut data = vec![0x11u8; 3]; // leading garbage
        data.extend_from_slice(&bytes);
        let second = 3 + units[0].len();
        data[second + 3] ^= 0x01; // the second unit fails its parity
        data.extend_from_slice(&units[0]);
        let mut ex = Extractor::new();
        ex.push(&data);
        let mut got = Vec::new();
        while let Some(u) = ex.next_unit().unwrap() {
            got.push(u);
        }
        let (rest, trailing) = ex.finish().unwrap();
        got.extend(rest);
        assert_eq!(trailing, 0);
        assert_eq!(got.len(), 2);
        assert_eq!(
            got[0].gap_before,
            Some(Gap {
                offset: 0,
                bytes: 3,
                ..Gap::default()
            })
        );
        assert_eq!(
            got[1].gap_before,
            Some(Gap {
                offset: second as u64,
                bytes: (units[1].len() + units[2].len()) as u64,
                resyncs: 1,
                ..Gap::default()
            })
        );
        let gaps: Vec<Gap> = got.iter().filter_map(|u| u.gap_before).collect();
        assert_eq!(
            gaps.iter().map(|g| g.bytes).sum::<u64>(),
            ex.stats.skipped_bytes
        );
        assert_eq!(
            gaps.iter().map(|g| g.resyncs).sum::<u64>(),
            ex.stats.resyncs
        );
        assert_eq!(ex.take_gap(), None);
    }

    /// A stream locked on TrueHD that loses sync stays TrueHD: a DVD-Audio
    /// major sync met while hunting for sync again is passed over, even one
    /// whose CRC holds, and the stream is found again at its own next major
    /// sync.
    #[test]
    fn a_stream_that_loses_sync_keeps_its_format() {
        let (stream, units) = stream();
        let mut data = stream.clone();
        data.extend_from_slice(&[0u8; 4]);
        data.extend_from_slice(&fbb_major_sync());
        data.extend_from_slice(&stream);
        let mut ex = Extractor::new();
        ex.push(&data);
        let mut got = Vec::new();
        while let Some(u) = ex.next_unit().unwrap() {
            got.push(u);
        }
        got.extend(ex.finish().unwrap().0);
        assert_eq!(ex.framer.format_sync, Some(crate::sync::SYNC_FBA));
        assert_eq!(got.len(), 2 * units.len());
        assert_eq!(got[units.len()].bytes, units[0]);
        assert!(got[units.len()].has_major_sync);
        assert_eq!(ex.stats.foreign_syncs, 1);
        assert_eq!(got[units.len()].gap_before.unwrap().foreign_syncs, 1);
        assert_eq!(ex.stats.resyncs, 1);
    }

    /// A DVD-Audio stream is locked onto by its own pattern, and from then on
    /// the TrueHD one is the foreign pattern.
    #[test]
    fn a_dvd_audio_stream_is_locked_onto_by_its_own_pattern() {
        let ms = fbb_major_sync();
        let seg = [0x5Au8; 4];
        let mut bytes = build_au(Some(&ms), &[&seg], &[], 0x0100);
        for k in 1..8 {
            bytes.extend_from_slice(&build_au(None, &[&seg], &[], 0x0100 + 0x28 * k));
        }
        let mut ex = Extractor::new();
        ex.push(&bytes);
        let first = ex.next_unit().unwrap().unwrap();
        assert!(first.has_major_sync);
        assert_eq!(ex.framer.format_sync, Some(SYNC_FBB));
        let mut units = 1;
        while ex.next_unit().unwrap().is_some() {
            units += 1;
        }
        units += ex.finish().unwrap().0.len();
        assert_eq!(units, 8);
        assert_eq!(ex.stats.resyncs, 0);
    }

    #[test]
    fn an_fbb_major_sync_that_does_not_verify_is_skipped_like_any_other() {
        // the DVD-Audio pattern with a broken CRC in front of a TrueHD stream:
        // before anything is locked onto it is a major sync of either format
        // that does not verify, skipped, and the stream behind it is locked
        // onto
        let mut fbb = fbb_major_sync();
        fbb[12] ^= 0x01;
        let (stream, units) = stream();
        let mut data = vec![0u8; 4];
        data.extend_from_slice(&fbb);
        data.extend_from_slice(&stream);
        let mut ex = Extractor::new();
        ex.push(&data);
        let mut got = Vec::new();
        while let Some(u) = ex.next_unit().unwrap() {
            got.push(u);
        }
        let (rest, trailing) = ex.finish().unwrap();
        got.extend(rest);
        assert_eq!(trailing, 0);
        assert_eq!(got.len(), 3);
        assert_eq!(got[0].bytes, units[0]);
        assert_eq!(ex.stats.foreign_syncs, 0);
        assert_eq!(ex.stats.major_sync_crc_failures, 1);
        assert_eq!(ex.stats.skipped_bytes, (4 + fbb.len()) as u64);
    }

    #[test]
    fn a_unit_that_spells_the_other_pattern_is_delivered_like_any_other() {
        // valid framing that happens to spell the DVD-Audio pattern where a
        // major sync would sit: a minor-sync unit, delivered, with no resync
        let ms = atmos_major_sync();
        let seg = [0x5Au8; 4];
        let au1 = build_au(Some(&ms), &[&seg, &seg, &seg, &seg], &[], 0x0100);
        let odd = fbb_pattern_minor_unit(0x0128);
        let au3 = build_au(None, &[&seg, &seg, &seg, &seg], &[], 0x0150);
        let mut data = au1;
        data.extend_from_slice(&odd);
        data.extend_from_slice(&au3);
        let mut ex = Extractor::new();
        ex.push(&data);
        let mut got = Vec::new();
        while let Some(u) = ex.next_unit().unwrap() {
            got.push(u);
        }
        let (rest, trailing) = ex.finish().unwrap();
        got.extend(rest);
        assert_eq!(trailing, 0);
        assert_eq!(got.len(), 3);
        assert_eq!(got[1].bytes, odd);
        assert!(!got[1].has_major_sync);
        assert_eq!(ex.stats.resyncs, 0);
        assert_eq!(ex.stats.foreign_syncs, 1);
    }

    #[test]
    fn an_fbb_pattern_inside_a_locked_stream_does_not_end_the_run() {
        // damage that leaves the DVD-Audio pattern where a major sync would sit
        // in a minor-sync unit: the unit fails its parity and the stream resyncs
        // at the next major sync, as for any other damage -- it used to end the
        // whole run with `UnsupportedFbb`
        let (bytes, units) = stream();
        let mut data = bytes.clone();
        let off = units[0].len();
        data[off + 4..off + 8].copy_from_slice(&SYNC_FBB.to_be_bytes());
        data.extend_from_slice(&units[0]);
        let mut ex = Extractor::new();
        ex.push(&data);
        let mut got = Vec::new();
        while let Some(u) = ex.next_unit().unwrap() {
            got.push(u);
        }
        let (rest, trailing) = ex.finish().unwrap();
        got.extend(rest);
        assert_eq!(trailing, 0);
        assert_eq!(got.len(), 2);
        assert!(got[1].resynced);
        assert_eq!(got[1].offset, bytes.len() as u64);
        assert_eq!(ex.stats.resyncs, 1);
        // the pattern is one pattern: it was counted where the unit was
        // refused and again by the search for sync
        assert_eq!(ex.stats.foreign_syncs, 1);
        assert_eq!(got[1].gap_before.unwrap().foreign_syncs, 1);
    }

    /// What the extractor makes of `data` handed over `chunk` bytes at a time.
    fn extract(data: &[u8], chunk: usize) -> (Vec<Unit>, u64, ExtractStats) {
        let mut ex = Extractor::new();
        let mut got = Vec::new();
        for piece in data.chunks(chunk) {
            ex.push(piece);
            while let Some(u) = ex.next_unit().unwrap() {
                got.push(u);
            }
        }
        let (rest, trailing) = ex.finish().unwrap();
        got.extend(rest);
        assert_eq!(ex.take_gap(), None);
        (got, trailing, ex.stats)
    }

    /// Three units as [`stream`] has them, long enough that a unit has not
    /// all arrived when its major sync has: the search for sync asks for
    /// `MAJOR_SYNC_PROBE` bytes, these units are several times that.
    fn long_stream() -> (Vec<u8>, Vec<Vec<u8>>) {
        let ms = atmos_major_sync();
        let seg = [0x5Au8; 60];
        let units = vec![
            build_au(Some(&ms), &[&seg, &seg, &seg, &seg], &[], 0x0100),
            build_au(None, &[&seg, &seg, &seg, &seg], &[], 0x0128),
            build_au(None, &[&seg, &seg, &seg, &seg], &[0, 0], 0x0150),
        ];
        assert!(units[0].len() > 4 * MAJOR_SYNC_PROBE);
        (units.concat(), units)
    }

    /// The unit sync is found again at says so whether it arrived in one read
    /// or in many. The flag was a local of the call that found sync, so a
    /// unit that had not all arrived by then was handed out, a call later,
    /// as if sync had never been lost before it: the same stream gave other
    /// units through a pipe than from a file read at once.
    #[test]
    fn the_unit_sync_is_found_again_at_says_so_however_the_reads_fall() {
        let (bytes, units) = long_stream();
        let mut data = bytes.clone();
        data[units[0].len() + 3] ^= 0x01; // the second unit fails its parity
        data.extend_from_slice(&bytes);
        let whole = extract(&data, data.len());
        assert_eq!(whole.0.len(), 4);
        assert!(whole.0[1].resynced);
        assert_eq!(whole.0[1].offset, bytes.len() as u64);
        assert_eq!(whole.0.iter().filter(|u| u.resynced).count(), 1);
        for chunk in [1, 2, 3, 5, 7, 16, 64, 65, 100, 1000] {
            assert_eq!(extract(&data, chunk), whole, "in reads of {chunk} bytes");
        }
    }

    /// A unit refused at its header is passed over whole. The search for sync
    /// starts a byte after the unit it refused, and the first major sync it
    /// meets is that unit's own, three bytes on: it verifies, and the
    /// extractor used to lock onto it there, a byte late, read a header out
    /// of the middle of the real one, lose sync again and repeat that for
    /// each of the four bytes. One loss of sync was counted as five, and a
    /// header read from the wrong place passes its parity one time in
    /// sixteen and takes as many bytes as it claims.
    #[test]
    fn a_unit_refused_at_its_header_is_not_found_again_by_its_own_major_sync() {
        let (bytes, units) = long_stream();
        let mut data = [&bytes[..], &bytes[..], &bytes[..]].concat();
        let second = bytes.len();
        // one bit of the timing word: the parity of the header fails, the
        // major sync behind it still verifies
        data[second + 3] ^= 0x01;
        let (got, trailing, stats) = extract(&data, data.len());
        assert_eq!(trailing, 0);
        assert_eq!(got.len(), 2 * units.len());
        assert_eq!(stats.resyncs, 1);
        assert_eq!(stats.skipped_bytes, bytes.len() as u64);
        assert_eq!(stats.major_sync_crc_failures, 0);
        assert_eq!(got[3].offset, 2 * bytes.len() as u64);
        assert!(got[3].resynced);
        assert_eq!(
            got[3].gap_before,
            Some(Gap {
                offset: second as u64,
                bytes: bytes.len() as u64,
                resyncs: 1,
                ..Gap::default()
            })
        );
        for chunk in [1, 7, 64, 1000] {
            assert_eq!(
                extract(&data, chunk),
                (got.clone(), trailing, stats),
                "in reads of {chunk} bytes"
            );
        }
    }

    /// A major sync whose CRC fails is one failure. The unit that carries it
    /// is refused where the stream is locked, and the search for sync that
    /// follows met the same major sync three bytes on and counted it again.
    #[test]
    fn a_major_sync_that_fails_its_crc_in_a_locked_stream_is_counted_once() {
        let (bytes, units) = long_stream();
        let mut data = [&bytes[..], &bytes[..], &bytes[..]].concat();
        let second = bytes.len();
        data[second + 4 + 10] ^= 0x04; // a bit of the major sync, under its CRC
        let (got, trailing, stats) = extract(&data, data.len());
        assert_eq!(trailing, 0);
        assert_eq!(got.len(), 2 * units.len());
        assert_eq!(stats.major_sync_crc_failures, 1);
        assert_eq!(stats.resyncs, 1);
        assert_eq!(
            got[3].gap_before,
            Some(Gap {
                offset: second as u64,
                bytes: bytes.len() as u64,
                major_sync_crc_failures: 1,
                resyncs: 1,
                ..Gap::default()
            })
        );
    }

    /// The search for sync still takes a major sync whose unit starts where
    /// the search does: the bytes before a stream's first unit, and a unit
    /// that follows damage directly, are found as they were.
    #[test]
    fn a_major_sync_whose_unit_starts_where_the_search_does_is_locked_onto() {
        let (bytes, units) = long_stream();
        // the damage ends exactly where the next major-sync unit begins
        let mut data = bytes.clone();
        data[units[0].len() + 3] ^= 0x01;
        data.extend_from_slice(&bytes);
        let (got, _, stats) = extract(&data, data.len());
        assert_eq!(got[1].offset, bytes.len() as u64);
        assert_eq!(
            stats.skipped_bytes,
            (units[1].len() + units[2].len()) as u64
        );
        // and a stream with nothing before its first unit loses nothing
        let (got, trailing, stats) = extract(&bytes, 1);
        assert_eq!((got.len(), trailing, stats.skipped_bytes), (3, 0, 0));
        // nor one with fewer bytes before it than a header takes
        let short = [&[0u8; 3][..], &bytes[..]].concat();
        let (got, _, stats) = extract(&short, 1);
        assert_eq!((got.len(), got[0].offset, stats.skipped_bytes), (3, 3, 3));
    }

    #[test]
    fn truncated_tail_is_reported() {
        let (bytes, units) = stream();
        let mut ex = Extractor::new();
        ex.push(&bytes[..bytes.len() - 3]);
        let mut n = 0;
        while ex.next_unit().unwrap().is_some() {
            n += 1;
        }
        assert_eq!(n, 2);
        let (rest, trailing) = ex.finish().unwrap();
        assert!(rest.is_empty());
        assert_eq!(trailing, (units[2].len() - 3) as u64);
    }

    /// A length damaged so near the end of the stream that the bytes it asks
    /// for never come does not take the units behind the next major sync
    /// with it, however the reads fall.
    #[test]
    fn r19_p11_a_length_past_the_end_does_not_hide_the_units_behind_it() {
        let (bytes, units) = long_stream();
        for damaged in 0..units.len() {
            let mut data = [&bytes[..], &bytes[..]].concat();
            let at: usize = units[..damaged].iter().map(Vec::len).sum();
            data[at] |= 0x0F; // 7680 bytes and more
            let whole = extract(&data, data.len());
            let (got, trailing, stats) = &whole;
            assert_eq!(got.len(), damaged + units.len(), "unit {damaged}");
            assert_eq!(*trailing, 0);
            let found = &got[damaged];
            assert_eq!(found.offset, bytes.len() as u64);
            assert_eq!(found.gap_before.unwrap().bytes, (bytes.len() - at) as u64);
            // nothing was locked onto before the first unit
            assert_eq!(stats.resyncs, 1);
            assert!(found.resynced);
            for chunk in [1, 7, 64, 1000] {
                assert_eq!(extract(&data, chunk), whole, "in reads of {chunk} bytes");
            }
        }
    }

    /// Only the end of the stream says that the bytes a length asks for never
    /// come: how much of it has been read so far does not. A damaged length
    /// that passes the check of its header takes the bytes it states.
    #[test]
    fn r19_p11_a_long_length_waits_for_its_bytes_however_the_reads_fall() {
        let (bytes, units) = long_stream();
        let mut data = bytes.repeat(8200 / bytes.len() + 3);
        let at = units[0].len();
        let nibble = data[at] & 0x0F ^ 0x0F;
        data[at] ^= nibble;
        data[at + 2] ^= nibble;
        let len = AuHeader::parse(&data[at..]).unwrap().length_bytes();
        assert!(len > 2 * bytes.len() && at + len < data.len());
        let whole = extract(&data, data.len());
        assert_eq!(whole.0[1].bytes.len(), len);
        for chunk in [1, 64, 1000] {
            assert_eq!(extract(&data, chunk), whole, "in reads of {chunk} bytes");
        }
    }

    /// Where no whole unit follows, what is left of a stream is the unit it
    /// was cut in: trailing bytes, all of them, and no loss of sync.
    #[test]
    fn r19_p11_a_cut_unit_stays_the_end_of_the_stream() {
        let (bytes, units) = long_stream();
        let two = [&bytes[..], &bytes[..]].concat();
        // cut inside a unit with a major sync, and inside one without
        for (left, whole) in [(units[0].len() - 2, 3), (90, 3), (units[0].len() + 40, 4)] {
            let (got, trailing, stats) = extract(&two[..bytes.len() + left], 64);
            assert_eq!(got.len(), whole);
            assert_eq!(trailing as usize, if whole == 3 { left } else { 40 });
            assert_eq!((stats.resyncs, stats.skipped_bytes), (0, 0));
        }
        // a damaged length, and behind it a major sync whose unit is cut, or
        // whose directory fails the check of its header
        let mut data = two[..bytes.len() + 90].to_vec();
        data[units[0].len()] |= 0x0F;
        let (got, trailing, stats) = extract(&data, 64);
        assert_eq!((got.len(), stats.resyncs), (1, 0));
        assert_eq!(trailing as usize, data.len() - units[0].len());
        let mut data = two[..bytes.len() + units[0].len()].to_vec();
        data[units[0].len()] |= 0x0F;
        data[bytes.len() + 3] ^= 0x01;
        let (got, trailing, stats) = extract(&data, 64);
        assert_eq!((got.len(), stats.resyncs), (1, 0));
        assert_eq!(trailing as usize, data.len() - units[0].len());
    }

    /// Nor does a whole unit of the other format make it a loss of sync: the
    /// stream is locked on one, and goes on with none of the other.
    #[test]
    fn r19_p11_a_unit_of_the_other_format_is_none_of_the_stream() {
        let (bytes, units) = long_stream();
        let segment = [0x5A; 60];
        let sync = fbb_major_sync();
        let substreams = usize::from(MajorSync::parse(&sync).unwrap().substreams);
        let other = build_au(Some(&sync), &vec![&segment[..]; substreams], &[], 0x0100);
        // it is one to lock onto by itself
        assert_eq!(extract(&other, 64).0.len(), 1);
        let mut data = [&bytes[..], &other[..]].concat();
        let at = units[0].len();
        data[at] |= 0x0F;
        let (got, trailing, stats) = extract(&data, 64);
        assert_eq!((got.len(), stats.resyncs, stats.foreign_syncs), (1, 0, 0));
        assert_eq!(trailing as usize, data.len() - at);
    }

    /// A major sync that states no substreams, or more than there are
    /// presentations, is none to lock onto, whatever its CRC says; it is no
    /// CRC failure either.
    #[test]
    fn r19_p11_a_major_sync_without_a_possible_substream_count_is_passed_over() {
        let (bytes, units) = long_stream();
        for substreams in [0u8, 5, 15] {
            let mut sync = atmos_major_sync();
            sync[16] = sync[16] & 0x0F | substreams << 4;
            let end = sync.len() - 2;
            let crc = oadec_bits::CRC16_MAJOR_SYNC.update_bytes(0, &sync[..end]);
            sync[end..].copy_from_slice(&crc.to_be_bytes());
            let parsed = MajorSync::parse(&sync).unwrap();
            assert!(parsed.crc_ok && parsed.substreams == substreams);
            let segment = [0x5A; 60];
            let segments = vec![&segment[..]; usize::from(substreams)];
            let odd = build_au(Some(&sync), &segments, &[0; 100], 0x0100);
            let (got, trailing, stats) = extract(&[&odd[..], &bytes[..]].concat(), 64);
            assert_eq!((got.len(), trailing), (3, 0), "{substreams}");
            assert_eq!(got[0].offset, odd.len() as u64);
            assert_eq!((stats.resyncs, stats.major_sync_crc_failures), (0, 0));
            // and in a stream that is locked it is damage like any other
            let (got, _, stats) = extract(&[&bytes[..], &odd[..], &bytes[..]].concat(), 64);
            assert_eq!(got.len(), 2 * units.len(), "{substreams}");
            assert_eq!((stats.resyncs, stats.major_sync_crc_failures), (1, 0));
            assert_eq!(stats.skipped_bytes, odd.len() as u64);
        }
    }

    /// The parity of a header is that of its whole directory: what a unit too
    /// short for it has of it is not judged, even where it adds up.
    #[test]
    fn a_directory_that_is_cut_has_no_parity() {
        let whole = [0x0F, 0, 0, 0, 0x10, 0x10, 0x20, 0x20];
        assert!(header_parity_ok(&whole[..6], 0, 1));
        assert!(!header_parity_ok(&whole[..6], 0, 2));
        assert!(!header_parity_ok(&whole[..7], 0, 2));
        assert!(header_parity_ok(&whole, 0, 2));
        // the first entry says that it has a second word
        let extra = [0x0F, 0, 0, 0, 0x90, 0x90, 0x20, 0x20];
        assert!(!header_parity_ok(&extra[..6], 0, 1));
        assert!(header_parity_ok(&extra, 0, 1));
        assert!(!header_parity_ok(&extra, 0, 2));
    }
}

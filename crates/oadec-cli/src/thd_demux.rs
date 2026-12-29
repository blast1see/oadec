//! Splits a Blu-ray audio dump that interleaves TrueHD access units with the
//! AC-3 core frames of the same track.
//!
//! A Blu-ray TrueHD track carries two elementary streams in one PES: the MLP
//! access units and an AC-3 core for players that cannot decode TrueHD. A
//! demultiplexer that copies the payload without separating them produces a
//! file that is neither. FFmpeg refuses such a file outright, MediaInfo
//! reports nothing, and a TrueHD parser resynchronises at every major sync and
//! throws away most of the stream.
//!
//! The two are separable without guessing, because both carry their own
//! length: an AC-3 syncframe declares its size in the header, and a TrueHD
//! access unit declares its own in the first two bytes. Walking the file and
//! taking whichever one parses reproduces the two streams exactly. On a
//! five-gigabyte dump it left no byte over.
//!
//! Almost any bytes state a length, so an access unit is one by more than its
//! own: its header passes its checks, or, where it does not, the unit stands
//! where the one before it ended and its length leads to where the stream
//! goes on. The first is a unit whatever its payload holds, the second a
//! damaged one, and it is kept. Bytes that are neither are left out of both
//! streams and counted (`docs/truehd.md`, *Blu-ray dumps that keep the AC-3
//! core in the same file*).

// A command that prints as it goes and is not offered as a call.
#![allow(clippy::print_stdout, clippy::print_stderr)]

use std::cell::Cell;
use std::fs::File;
use std::io::{Read, Write};
use std::path::Path;

use anyhow::{Context, Result, bail};
use oadec_bits::{CRC8_SUBSTREAM, CRC8_SUBSTREAM_INIT, fold_nibble, xor_bytes};
use oadec_eac3::FrameHeader;
use oadec_eac3::frame::crc_ok;
use oadec_engine::output::{Cut, NewFile, OutputGuard, access_units_end_short};
use oadec_truehd::segment::PARITY_XOR;
use oadec_truehd::{AccessUnit, AuHeader, Extractor, MajorSync, StreamConfig};

/// Read window. Large enough for any access unit or syncframe with room to
/// look one unit ahead.
const WINDOW: usize = 1 << 20;

/// The sync word of an AC-3 or E-AC-3 frame.
const SYNC: [u8; 2] = [0x0B, 0x77];
/// Bytes of access units after a major sync past which a stream has none for
/// longer than any does.
const LONGEST_INTERVAL: usize = 4 << 20;

/// Access units one after another whose headers hold that are a stream, no
/// major sync among them. Chance passes the check of one in 16.
const SURE: usize = 8;

/// What the walk found at one position.
#[derive(Debug, PartialEq, Eq)]
enum Unit {
    Core(usize),
    TrueHd {
        len: usize,
        /// Its header fails a check: it is taken for where it stands.
        damaged: bool,
    },
}

/// The bytes read of a dump, and what is known of the stream in them.
struct Dump<'a> {
    buf: &'a [u8],
    /// `buf` ends where the dump does.
    last: bool,
    /// What the last major sync says, or the first one to come.
    config: Option<&'a StreamConfig>,
    /// Where neither stream begins, from the first offset up to the second:
    /// [`Dump::is_apart`] has looked there.
    clear: &'a Cell<(usize, usize)>,
}

impl Dump<'_> {
    /// The unit at `at`, if the bytes there are one. `after_unit` says that
    /// the unit before ended there.
    ///
    /// None is taken that the stream begins again inside of, but where the
    /// units on both sides of it are whole: its length is one met by chance.
    ///
    /// `holds` says that the access unit at `at` is known to be sound, and
    /// what is returned with the unit that the one behind it is: the walk
    /// meets each twice, and most of what it does is that check.
    fn unit_at(&self, at: usize, after_unit: bool, holds: bool) -> Option<(Unit, bool)> {
        let core = core_len(self.buf, at);
        if let Some(len) = core {
            let end = at + len;
            // the end of the dump proves nothing of what stands by itself
            let stands = after_unit || end != self.buf.len();
            if self.core_holds(at, len)
                || stands && !self.begins(at) && self.goes_on(end) && self.is_apart(at, end)
            {
                return Some((Unit::Core(len), false));
            }
        }
        // an access unit may open with the bytes a core frame does
        let unit = self.access_unit_at(at, after_unit, holds, core.is_some());
        if unit.is_none()
            && let Some(len) = core
            && after_unit
            && self.leads_on(at, at + len)
        {
            return Some((Unit::Core(len), false));
        }
        unit
    }

    /// [`Dump::unit_at`] for an access unit. Of one that `alike` says opens
    /// like a core frame the length may be those bytes: whatever is behind it,
    /// neither stream begins inside.
    fn access_unit_at(
        &self,
        at: usize,
        after_unit: bool,
        holds: bool,
        alike: bool,
    ) -> Option<(Unit, bool)> {
        let len = truehd_len(self.buf, at)?;
        let end = at + len;
        let damaged = !holds && !self.is_sound(at);
        let mut next_holds = false;
        let taken = if !after_unit {
            self.begins(at)
        } else if damaged {
            self.leads_on(at, end)
        } else {
            let edge = self.is_edge(end);
            next_holds = !edge && self.is_sound(end);
            (edge || next_holds) && !alike || self.is_apart(at, end)
        };
        taken.then_some((Unit::TrueHd { len, damaged }, next_holds))
    }

    /// The access unit at `at` and the configuration in force after it,
    /// where the dump holds all of it and every check of its header holds.
    fn sound(&self, at: usize) -> Option<(AccessUnit, StreamConfig)> {
        let len = truehd_len(self.buf, at)?;
        let unit = self.buf.get(at..at + len)?;
        let (unit, config) = AccessUnit::parse(unit, self.config).ok()?;
        let holds = unit.header_parity_ok && unit.major_sync.as_ref().is_none_or(|ms| ms.crc_ok);
        holds.then_some((unit, config))
    }

    /// Whether [`Dump::sound`] finds a unit at `at`. The walk asks it of
    /// every one, so what it does not need of a unit is not read.
    fn is_sound(&self, at: usize) -> bool {
        let Some(config) = self.config else {
            return self.sound(at).is_some();
        };
        let unit = truehd_len(self.buf, at).and_then(|len| self.buf.get(at..at + len));
        let Some(unit) = unit else {
            return false;
        };
        if MajorSync::pattern_at(&unit[4..]) == Some(config.format_sync) {
            return self.sound(at).is_some();
        }
        // the directory: where each segment ends, and a word more if the
        // first bit says so
        let (mut start, mut segments_end) = (4, 0);
        for _ in 0..config.substreams {
            let Some(&[high, low]) = unit.get(start..).and_then(<[u8]>::first_chunk) else {
                return false;
            };
            let end = usize::from(u16::from_be_bytes([high & 0x0F, low])) * 2;
            if end < segments_end {
                return false;
            }
            segments_end = end;
            start += if high & 0x80 == 0 { 2 } else { 4 };
        }
        start + segments_end <= unit.len() && fold_nibble(xor_bytes(&unit[..start])) == 0xF
    }

    /// Whether a core frame is at `at`, or the end of the dump.
    fn is_edge(&self, at: usize) -> bool {
        at == self.buf.len() || core_len(self.buf, at).is_some()
    }

    /// Whether the dump holds all of the core frame of `len` bytes at `at`
    /// and its CRC holds.
    fn core_holds(&self, at: usize, len: usize) -> bool {
        let frame = self.buf.get(at..at + len);
        frame.is_some_and(|frame| FrameHeader::parse(frame).is_ok_and(|h| crc_ok(frame, &h)))
    }

    /// Whether neither stream begins inside `at..end`.
    ///
    /// Where bytes that open like units follow each other closely, the same
    /// ones are inside of many: what has been looked at is kept.
    fn is_apart(&self, at: usize, end: usize) -> bool {
        let (from, end) = (at + 1, end.min(self.buf.len()));
        let (mut first, mut next) = self.clear.get();
        if !(first..=next).contains(&from) {
            (first, next) = (from, from);
        }
        let begins = |at| {
            self.begins(at) || core_len(self.buf, at).is_some_and(|len| self.core_holds(at, len))
        };
        while next < end && !begins(next) {
            next += 1;
        }
        self.clear.set((first, next));
        next >= end
    }

    /// Whether the unit at `at`, that ends at `end`, or that and up to three
    /// more, all of them damaged, lead to where the stream goes on.
    fn leads_on(&self, at: usize, mut end: usize) -> bool {
        for _ in 0..4 {
            if self.goes_on(end) {
                return self.is_apart(at, end);
            }
            match core_len(self.buf, end).or_else(|| truehd_len(self.buf, end)) {
                Some(len) => end += len,
                None => return false,
            }
        }
        false
    }

    /// Whether the TrueHD stream begins, or begins again, at `at`, whatever
    /// lies before: with a major sync, or with an access unit every segment
    /// of which holds its parity and its CRC. The check of a header is met
    /// by chance too often, and the length behind it leads to a real unit
    /// often enough.
    ///
    /// The directory of a unit, read as a header of its own, has segments that
    /// hold behind it: the unit also ends with them, or where the stream goes
    /// on.
    fn begins(&self, at: usize) -> bool {
        self.sound(at).is_some_and(|(unit, _)| {
            let len = unit.header.length_bytes();
            unit.major_sync.is_some()
                || (unit.segments_end() == len || self.goes_on(at + len))
                    && (0..unit.directory.len()).all(|i| {
                        let segment = &self.buf[at..][unit.segment_range(i)];
                        unit.directory[i].crc_present
                            && segment
                                .split_last_chunk::<2>()
                                .is_some_and(|(data, check)| {
                                    // the parity first: it is met by chance
                                    // once in 256, and the CRC takes longer
                                    check[0] == xor_bytes(data) ^ PARITY_XOR
                                        && check[1]
                                            == CRC8_SUBSTREAM
                                                .update_bytes(CRC8_SUBSTREAM_INIT, data)
                                })
                    })
        })
    }

    /// Whether the stream goes on from `at`: with a core frame whose CRC
    /// holds, or with access units whose headers hold up to such a frame, a
    /// major sync, [`SURE`] of them, or the end of the dump, be it inside a
    /// unit after two of them. One damaged core frame among them is passed
    /// over: it proves nothing, and nothing against them.
    fn goes_on(&self, mut at: usize) -> bool {
        let (mut units, mut passed_over) = (0, false);
        while units < SURE {
            if at == self.buf.len() {
                return self.last;
            }
            let core = core_len(self.buf, at);
            if core.is_some_and(|len| self.core_holds(at, len)) {
                return true;
            }
            match (self.sound(at), core) {
                (Some((unit, _)), _) if unit.major_sync.is_some() => return true,
                (Some((unit, _)), _) => {
                    at += unit.header.length_bytes();
                    units += 1;
                }
                (None, Some(len)) if units > 0 && !passed_over && at + len <= self.buf.len() => {
                    at += len;
                    passed_over = true;
                }
                (None, _) => {
                    return self.last
                        && units >= 2
                        && truehd_len(self.buf, at).is_some_and(|len| at + len > self.buf.len());
                }
            }
        }
        true
    }

    /// What the first major sync of an access unit that holds says of the
    /// stream.
    fn first_config(&self) -> Option<StreamConfig> {
        (4..self.buf.len())
            .filter(|&at| MajorSync::pattern_at(&self.buf[at..]).is_some())
            .find_map(|at| self.sound(at - 4).map(|(_, config)| config))
    }
}

/// The length of an AC-3 or E-AC-3 syncframe at `at`.
fn core_len(buf: &[u8], at: usize) -> Option<usize> {
    // asked of every unit, and few are one
    let head = buf.get(at..).filter(|head| head.starts_with(&SYNC))?;
    let header = FrameHeader::parse(head).ok()?;
    (header.frame_bytes >= 8).then_some(header.frame_bytes)
}

/// The length of a TrueHD access unit at `at`.
fn truehd_len(buf: &[u8], at: usize) -> Option<usize> {
    let head = buf.get(at..)?;
    let len = AuHeader::parse(head).ok()?.length_bytes();
    (len >= 8).then_some(len)
}

/// Counts of one run.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Split {
    pub access_units: u64,
    pub core_frames: u64,
    pub truehd_bytes: u64,
    pub core_bytes: u64,
    /// Access units whose header fails a check, among the ones written.
    pub damaged_units: u64,
    /// Bytes that belonged to neither stream.
    pub stray_bytes: u64,
}

/// Whether the bytes left of the file after a whole unit begin another one
/// that it does not hold the end of, rather than padding, a tag or a damaged
/// unit with whole ones behind it. `units` are the access units before them,
/// from a major sync on.
fn begins_a_unit(units: &[u8], left: &[u8]) -> bool {
    let whole = |at| {
        core_len(left, at).is_some_and(|len| at + len <= left.len())
            || MajorSync::pattern_at(&left[at..]).is_some()
    };
    match core_len(left, 0) {
        Some(len) => {
            len > left.len()
                && !(1..left.len()).any(|at| whole(at) || units_follow(units, left, at))
        }
        // the sync word, or its first byte, and not the header it opens
        None if left.len() < 8 && SYNC.starts_with(&left[..left.len().min(2)]) => true,
        None => access_units_end_short(&[units, left].concat()),
    }
}

/// Whether two access units or more, whose checks hold, go on from `at` to the
/// end of `left`. The length of one alone is met by chance in a cut frame.
fn units_follow(units: &[u8], left: &[u8], at: usize) -> bool {
    let mut end = at;
    while let Some(len) = truehd_len(left, end) {
        end += len;
    }
    if end != left.len() {
        return false;
    }
    let mut extractor = Extractor::new();
    extractor.push(&[units, &left[at..]].concat());
    let Ok((found, 0)) = extractor.finish() else {
        return false;
    };
    // none of them is passed over: without a major sync, which the caller has
    // looked for, nothing is found behind a unit whose check fails
    let from = found.partition_point(|unit| unit.offset < units.len() as u64);
    found[from..].len() > 1
}

/// Splits `path` into `truehd` and, when asked for, `core`. Each takes its
/// name when the file has been read to its end. Of a file that ends inside a
/// unit, or cannot be read further, both are partial; a stream without a
/// TrueHD access unit, and a write that fails, leave neither.
pub fn run(path: &Path, truehd: &Path, core: Option<&Path>) -> Result<()> {
    let input = File::open(path).with_context(|| format!("opening {}", path.display()))?;
    let guard = OutputGuard::for_open_input(&input)
        .with_context(|| format!("opening {}", path.display()))?;
    demux(input, &guard, path, truehd, core).map(|_| ())
}

/// [`run`] on `input`, the open file at `path`.
fn demux(
    mut input: impl Read,
    guard: &OutputGuard,
    path: &Path,
    truehd: &Path,
    core: Option<&Path>,
) -> Result<Split> {
    let create = |p: &Path| {
        NewFile::create(p, guard.clone()).with_context(|| format!("creating {}", p.display()))
    };
    let mut thd = create(truehd)?;
    let mut ac3 = core.map(create).transpose()?;

    let mut buf: Vec<u8> = Vec::with_capacity(2 * WINDOW);
    let mut chunk = vec![0u8; WINDOW];
    let mut pos = 0usize;
    let mut eof = false;
    let mut s = Split::default();
    let mut cut = None;
    let mut unread = None;
    // the last bytes taken were a whole unit
    let mut after_unit = false;
    // and the access unit behind them is known to be sound
    let mut holds = false;
    // the access units since the last major sync
    let mut units = Vec::new();
    // what the last major sync says, before the first one what that will say
    let mut config = None;
    let clear = Cell::new((0, 0));
    loop {
        let unread_from = buf.len() - pos;
        while !eof && buf.len() - pos < WINDOW {
            buf.drain(..pos);
            pos = 0;
            clear.set((0, 0));
            let n = input.read(&mut chunk).unwrap_or_else(|e| {
                unread = Some(e);
                0
            });
            if n == 0 {
                eof = true;
            } else {
                buf.extend_from_slice(&chunk[..n]);
            }
        }
        if pos >= buf.len() {
            break;
        }
        let dump = |config| Dump {
            buf: &buf,
            last: eof,
            config,
            clear: &clear,
        };
        if config.is_none() && buf.len() - pos > unread_from {
            config = dump(None).first_config();
        }
        let dump = dump(config.as_ref());
        match dump.unit_at(pos, after_unit, holds) {
            Some((Unit::Core(len), _)) if pos + len <= buf.len() => {
                if let Some(w) = ac3.as_mut() {
                    w.write_all(&buf[pos..pos + len])?;
                }
                s.core_frames += 1;
                s.core_bytes += len as u64;
                pos += len;
                after_unit = true;
                holds = false;
            }
            Some((Unit::TrueHd { len, damaged }, next_holds)) if pos + len <= buf.len() => {
                let unit = &buf[pos..pos + len];
                thd.write_all(unit)?;
                let synced = MajorSync::pattern_at(&unit[4..]).is_some();
                if synced || units.len() > LONGEST_INTERVAL {
                    units.clear();
                }
                units.extend_from_slice(unit);
                // read with what the major sync says, not with what was before
                holds = next_holds && !synced;
                if synced && let Some((_, now)) = dump.sound(pos) {
                    config = Some(now);
                    clear.set((0, 0));
                }
                s.access_units += 1;
                s.damaged_units += u64::from(damaged);
                s.truehd_bytes += len as u64;
                pos += len;
                after_unit = true;
            }
            // no unit, or one the dump does not hold the end of
            _ => {
                if eof && after_unit && begins_a_unit(&units, &buf[pos..]) {
                    cut = Some(Cut::Input);
                }
                after_unit = false;
                holds = false;
                s.stray_bytes += 1;
                pos += 1;
            }
        }
    }
    if unread.is_some() {
        cut = Some(Cut::Decode);
    }
    if s.access_units == 0 {
        if let Some(e) = unread {
            return Err(e).with_context(|| format!("reading {}", path.display()));
        }
        bail!("no TrueHD access unit in {}", path.display());
    }
    thd.ready(cut)?;
    if let Some(ac3) = &mut ac3 {
        ac3.ready(cut)?;
    }
    // the two are streams of their own: one that cannot have its name does
    // not keep the other from its own
    let thd = thd.finish(cut);
    let ac3 = ac3.map(|mut w| w.finish(cut)).transpose();
    for file in [
        thd.as_ref().ok(),
        ac3.as_ref().ok().and_then(Option::as_ref),
    ] {
        if let Some(line) = file.and_then(|f| f.said()) {
            eprintln!("{line}");
        }
    }
    if let Some(e) = unread {
        return Err(e).with_context(|| format!("reading {}", path.display()));
    }
    println!(
        "TrueHD: {} access units, {} bytes -> {}",
        s.access_units,
        s.truehd_bytes,
        thd?.path.display()
    );
    match ac3? {
        Some(file) => println!(
            "core:   {} frames, {} bytes -> {}",
            s.core_frames,
            s.core_bytes,
            file.path.display()
        ),
        None => println!("core:   {} frames dropped", s.core_frames),
    }
    if s.damaged_units > 0 {
        println!(
            "{} access units with a damaged header kept",
            s.damaged_units
        );
    }
    if s.stray_bytes > 0 {
        println!("{} bytes belonged to neither stream", s.stray_bytes);
    }
    Ok(s)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(name: &str) -> Vec<u8> {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
        std::fs::read(dir.join(name)).unwrap()
    }

    /// The access units of a fixture, and whether each has a major sync.
    fn units_of(name: &str) -> Vec<(Vec<u8>, bool)> {
        let mut extractor = Extractor::new();
        extractor.push(&fixture(name));
        let (units, 0) = extractor.finish().unwrap() else {
            panic!("a whole stream")
        };
        units
            .into_iter()
            .map(|unit| (unit.bytes, unit.has_major_sync))
            .collect()
    }

    /// The first frames of a fixture that stand for a core.
    fn frames() -> Vec<Vec<u8>> {
        let stream = fixture("authored-scene.ec3");
        let len = core_len(&stream, 0).unwrap();
        stream.chunks_exact(len).take(12).map(Vec::from).collect()
    }

    /// What a run makes of `dump`: its counts, the access units and the core.
    fn split(name: &str, dump: &[u8]) -> Result<(Split, Vec<u8>, Vec<u8>)> {
        // a folder of this process and test alone
        let dir = std::env::temp_dir().join(format!("oadec-demux-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (thd, core) = (dir.join("out.thd"), dir.join("core.ac3"));
        let done = demux(
            dump,
            &OutputGuard::default(),
            Path::new("in"),
            &thd,
            Some(&core),
        )
        .map(|split| {
            (
                split,
                std::fs::read(&thd).unwrap(),
                std::fs::read(&core).unwrap(),
            )
        });
        std::fs::remove_dir_all(&dir).unwrap();
        done
    }

    /// The units of a dump, in order: a core frame before every ninth access
    /// unit, and whether each is one.
    fn dump_of(units: &[(Vec<u8>, bool)]) -> Vec<(Vec<u8>, bool)> {
        let mut frames = frames().into_iter().cycle();
        let mut out = Vec::new();
        for (k, (unit, _)) in units.iter().enumerate() {
            if k % 9 == 0 {
                out.push((frames.next().unwrap(), true));
            }
            out.push((unit.clone(), false));
        }
        out
    }

    fn joined<'a>(units: impl IntoIterator<Item = &'a (Vec<u8>, bool)>) -> Vec<u8> {
        units
            .into_iter()
            .flat_map(|(unit, _)| unit)
            .copied()
            .collect()
    }

    /// The access units and the core frames of a dump, each as one stream.
    fn streams(dump: &[(Vec<u8>, bool)]) -> (Vec<u8>, Vec<u8>) {
        (
            joined(dump.iter().filter(|(_, core)| !core)),
            joined(dump.iter().filter(|(_, core)| *core)),
        )
    }

    const STREAMS: [&str; 4] = [
        "truehd-20-44k.thd",
        "truehd-51-88k.thd",
        "mlp-51-96k.mlp",
        "authored-scene.mlp",
    ];

    #[test]
    fn a_run_of_units_splits_without_leftovers() {
        for name in STREAMS {
            let mut units = units_of(name);
            units.truncate(700);
            // from its first unit on, and from inside an interval on
            for from in [0, 5] {
                let dump = dump_of(&units[from..]);
                let (split, thd, core) = split("whole", &joined(&dump)).unwrap();
                let (want_thd, want_core) = streams(&dump);
                assert!(thd == want_thd && core == want_core, "{name} from {from}");
                assert_eq!((split.stray_bytes, split.damaged_units), (0, 0));
                assert_eq!(split.access_units as usize, units.len() - from);
                assert_eq!(split.truehd_bytes as usize, thd.len());
            }
        }
    }

    /// Bytes that are neither stream go into neither, wherever they lie: a
    /// length that leads from them to the next unit makes them none.
    #[test]
    fn r19_p11_bytes_of_neither_stream_are_left_out() {
        let mut linked = [0xAA; 32];
        linked[..2].copy_from_slice(&[0x00, 0x10]);
        let mut far = [0x55; 90];
        far[..2].copy_from_slice(&[0x3F, 0xFF]);
        for name in STREAMS {
            let mut units = units_of(name);
            units.truncate(300);
            let dump = dump_of(&units);
            let (want_thd, want_core) = streams(&dump);
            for stray in [
                &linked[..],
                &far,
                &[0; 700],
                &[0x0B, 0x77, 1, 2, 3],
                b"a tag",
            ] {
                // before the first unit, a core frame, and an access unit
                for at in [0, 20, 25] {
                    if at > 0 && stray == &linked[..] {
                        continue; // a damaged unit, as far as anyone can tell
                    }
                    let bytes = [&joined(&dump[..at]), stray, &joined(&dump[at..])].concat();
                    let (split, thd, core) = split("stray", &bytes).unwrap();
                    let at = format!("{name}, {} bytes at {at}", stray.len());
                    assert_eq!(split.stray_bytes as usize, stray.len(), "{at}: {stray:?}");
                    assert!(thd == want_thd && core == want_core, "{at}: {stray:?}");
                    assert_eq!(split.damaged_units, 0, "{at}: {stray:?}");
                }
            }
        }
    }

    /// An access unit whose header or major sync is damaged, but not the
    /// length, is one still: it stands where a unit does and leads to the
    /// next.
    #[test]
    fn r19_p11_a_damaged_access_unit_is_kept() {
        for name in STREAMS {
            let mut units = units_of(name);
            units.truncate(300);
            let major = (1..units.len()).find(|&k| units[k].1).unwrap();
            let last = units.len() - 1;
            // the timing of a unit, a major sync, two units in a row, the last
            for (hit, byte) in [(&[25][..], 3), (&[major], 14), (&[30, 31], 3), (&[last], 3)] {
                let mut units = units.clone();
                for &k in hit {
                    units[k].0[byte] ^= 0x04;
                }
                let dump = dump_of(&units);
                let (split, thd, core) = split("damaged", &joined(&dump)).unwrap();
                let (want_thd, want_core) = streams(&dump);
                assert!(thd == want_thd && core == want_core, "{name}: {hit:?}");
                assert_eq!(split.damaged_units as usize, hit.len(), "{name}: {hit:?}");
                assert_eq!(split.stray_bytes, 0, "{name}: {hit:?}");
            }
        }
    }

    /// A unit whose length is damaged has no end, and is left out with a
    /// count of its bytes; it takes none of the units behind it along. So is
    /// a core frame whose header is.
    #[test]
    fn r19_p11_a_damaged_length_costs_its_own_unit() {
        for name in STREAMS {
            let mut units = units_of(name);
            units.truncate(300);
            let dump = dump_of(&units);
            let core = dump.iter().rposition(|(_, core)| *core).unwrap() - 10;
            // the last access unit but two
            let near = dump.iter().enumerate().filter(|(_, (_, core))| !core);
            let near = near.rev().nth(2).unwrap().0;
            assert!(dump[core].1 && !dump[25].1);
            for (at, byte, value) in [
                (25, 0, 0x0F),
                (25, 1, 0x55),
                (near, 0, 0x0F),
                (core, 0, 0xFF),
                (core, 1, 0x01),
                (core, 2, 0x07),
            ] {
                let mut damaged = dump.clone();
                damaged[at].0[byte] ^= value;
                let (split, thd, core) = split("length", &joined(&damaged)).unwrap();
                let bytes = damaged.remove(at).0.len();
                let (want_thd, want_core) = streams(&damaged);
                let at = format!("{name}: byte {byte} of unit {at}");
                assert!(thd == want_thd, "{at}");
                assert!(core == want_core, "{at}");
                assert_eq!(split.stray_bytes as usize, bytes, "{at}");
            }
        }
    }

    /// A damaged length that leads to where a unit begins, over whole ones,
    /// takes none of them along either.
    #[test]
    fn r19_p11_a_damaged_length_does_not_step_over_units() {
        for name in STREAMS {
            let mut units = units_of(name);
            units.truncate(300);
            let dump = dump_of(&units);
            let mut hit = 0;
            for at in 12..18 {
                let words = joined(&dump[at..at + 3]).len() / 2;
                let mut damaged = dump.clone();
                let head = &mut damaged[at].0;
                let was = u16::from_be_bytes([head[0], head[1]]);
                let now = was & 0xF000 | words as u16;
                // where the check of the header does not see it, nothing does
                if oadec_bits::fold_nibble(xor_bytes(&(was ^ now).to_be_bytes())) == 0 {
                    continue;
                }
                hit += 1;
                head[..2].copy_from_slice(&now.to_be_bytes());
                let (split, thd, core) = split("over", &joined(&damaged)).unwrap();
                let bytes = damaged.remove(at).0.len();
                let (want_thd, want_core) = streams(&damaged);
                assert!(thd == want_thd && core == want_core, "{name}: {at}");
                assert_eq!(split.stray_bytes as usize, bytes, "{name}: {at}");
            }
            assert!(hit > 0, "{name}");
        }
    }

    /// Behind bytes of neither stream the check of a header is not enough:
    /// the stream begins again at the first unit whose segments hold.
    #[test]
    fn r19_p11_a_stream_begins_again_where_the_segments_hold() {
        for name in STREAMS {
            let mut units = units_of(name);
            units.truncate(300);
            let (unit, _) = AccessUnit::parse(&units[22].0, Some(&config_of(&units))).unwrap();
            // the parity, and the CRC, of its last segment
            for back in [2, 1] {
                let mut dump = dump_of(&units);
                assert!(dump[25].0 == units[22].0);
                dump[25].0[unit.segments_end() - back] ^= 0x01;
                let bytes = [&joined(&dump[..25]), &b"a tag"[..], &joined(&dump[25..])].concat();
                let (split, thd, core) = split("again", &bytes).unwrap();
                let left_out = 5 + dump.remove(25).0.len();
                let (want_thd, want_core) = streams(&dump);
                assert!(thd == want_thd && core == want_core, "{name}: {back}");
                assert_eq!(split.stray_bytes as usize, left_out, "{name}: {back}");
            }
        }
    }

    /// `unit`, an access unit without a major sync, with nought behind its
    /// segments up to the length that opens it with the sync word of a core
    /// frame, and its timing set for the check of its header; none where what
    /// follows the sync word is no header of a frame.
    fn opens_like_a_core(unit: &[u8], config: &StreamConfig) -> Option<Vec<u8>> {
        let mut unit = unit.to_vec();
        unit.resize(2 * 0xB77, 0);
        unit[..2].copy_from_slice(&SYNC);
        let nibble = (0..16).find(|nibble| {
            unit[3] = unit[3] & 0xF0 | nibble;
            AccessUnit::parse(&unit, Some(config))
                .unwrap()
                .0
                .header_parity_ok
        });
        nibble.unwrap();
        (core_len(&unit, 0)? < unit.len()).then_some(unit)
    }

    /// `frame` with its CRC words made to hold: the first one is taken as it
    /// is, and the end of what it covers made to fit.
    fn with_crc(mut frame: Vec<u8>) -> Vec<u8> {
        let words = frame.len() / 2;
        for end in [(words >> 1) + (words >> 3), words] {
            frame[2 * end - 2..2 * end].fill(0);
            let crc = oadec_eac3::frame::CRC16.update_bytes(0, &frame[2..2 * end]);
            frame[2 * end - 2..2 * end].copy_from_slice(&crc.to_be_bytes());
        }
        frame
    }

    /// What the major syncs of a stream say.
    fn config_of(units: &[(Vec<u8>, bool)]) -> StreamConfig {
        AccessUnit::parse(&units[0].0, None).unwrap().1
    }

    /// An access unit of 5 870 bytes opens with the sync word of a core frame,
    /// and its directory may read as the header of one. It is an access unit
    /// all the same: behind another one or not, with a segment damaged, with a
    /// damaged header, and whatever stands where the frame would end.
    #[test]
    fn r19_p11_a_unit_that_opens_like_a_core_frame_is_an_access_unit() {
        let mut met = 0;
        for name in STREAMS {
            let mut units = units_of(name);
            units.truncate(300);
            let config = config_of(&units);
            for k in 9..40 {
                if units[k].1 {
                    continue;
                }
                let Some(wide) = opens_like_a_core(&units[k].0, &config) else {
                    continue;
                };
                met += 1;
                let frame = core_len(&wide, 0).unwrap();
                // where the frame would end: the header of a unit, and no
                // unit; the header of a frame, and no frame
                let mut unit = wide.clone();
                unit[frame..][..units[41].0.len()].copy_from_slice(&units[41].0);
                unit[frame + units[41].0.len() - 1] ^= 1;
                let again_with = |unit: &[u8]| {
                    let mut unit = unit.to_vec();
                    let frame = core_len(&unit, 0).unwrap();
                    unit.copy_within(..8, frame);
                    unit
                };
                let again = again_with(&wide);
                // or the headers of ten units, one behind the other, and no
                // segments that hold: the unit's own do
                let mut headers = wide.clone();
                let len = (4 + 2 * usize::from(config.substreams)).max(8);
                for header in headers[frame..].chunks_exact_mut(len).take(10) {
                    header[1] = len as u8 / 2;
                    header[0] = (fold_nibble(header[1]) ^ 0xF) << 4;
                }
                let mut segment = wide.clone();
                let (parsed, _) = AccessUnit::parse(&wide, Some(&config)).unwrap();
                segment[parsed.segments_end() - 1] ^= 1;
                let mut header = wide.clone();
                header[3] ^= 1;
                for (what, (wide, damaged)) in [
                    (wide.clone(), 0),
                    (unit, 0),
                    (again, 0),
                    (headers, 0),
                    (again_with(&segment), 0),
                    (again_with(&header), 1),
                    (segment, 0),
                    (header, 1),
                ]
                .into_iter()
                .enumerate()
                {
                    let mut units = units.clone();
                    let mut like = [&wide[..6], &[0xAA; 5870]].concat();
                    like.truncate(core_len(&wide, 0).unwrap());
                    let like = with_crc(like);
                    units[k].0 = wide;
                    // among core frames of another length, and of that one
                    let other = dump_of(&units);
                    let mut same = other.clone();
                    for (unit, _) in same.iter_mut().filter(|(_, core)| *core) {
                        unit.clone_from(&like);
                    }
                    for dump in [other, same] {
                        let (split, thd, core) = split("alike", &joined(&dump)).unwrap();
                        let (want_thd, want_core) = streams(&dump);
                        assert!(thd == want_thd && core == want_core, "{name}: {k}, {what}");
                        assert_eq!((split.stray_bytes, split.damaged_units), (0, damaged));
                    }
                }
                // behind bytes of neither stream
                units[k].0 = opens_like_a_core(&units[k].0, &config).unwrap();
                let bytes = [&joined(&units[..k]), &b"a tag"[..], &joined(&units[k..])].concat();
                let (split, thd, core) = split("alike", &bytes).unwrap();
                assert!(thd == joined(&units) && core.is_empty(), "{name}: {k}");
                assert_eq!((split.stray_bytes, split.damaged_units), (5, 0));
                break;
            }
        }
        assert!(met > 1, "{met}");
    }

    /// An AC-3 frame of 2 560 bytes whose CRC words hold and whose first bytes
    /// pass every check of an access unit of 5 870 bytes.
    fn frame_like_a_unit(config: &StreamConfig) -> Vec<u8> {
        let mut frame = [0xAA; 2560];
        frame[..2].copy_from_slice(&SYNC);
        for k in 0..usize::from(config.substreams) {
            frame[4 + 2 * k..][..2].copy_from_slice(&[0x24, 0x40 + k as u8]);
        }
        let mut padded = [&frame[..], &[0; 5870 - 2560]].concat();
        let first = (0..16).find(|nibble| {
            padded[2] = *nibble;
            AccessUnit::parse(&padded, Some(config))
                .unwrap()
                .0
                .header_parity_ok
        });
        frame[2] = first.unwrap();
        with_crc(frame.to_vec())
    }

    /// The other way round: a core frame whose first bytes read as the header
    /// of an access unit is a core frame, a damaged one too as long as the
    /// stream goes on behind it.
    #[test]
    fn r19_p11_a_core_frame_that_reads_as_a_unit_is_a_core_frame() {
        for name in STREAMS {
            let mut units = units_of(name);
            units.truncate(300);
            let frame = frame_like_a_unit(&config_of(&units));
            let header = FrameHeader::parse(&frame).unwrap();
            assert_eq!(header.frame_bytes, frame.len());
            assert!(crc_ok(&frame, &header));
            let mut broken = frame.clone();
            broken[2000] ^= 1;
            let mut dump = dump_of(&units);
            for (unit, core) in &mut dump {
                if *core {
                    unit.clone_from(&frame);
                }
            }
            let core = (20..).find(|&k| dump[k].1).unwrap();
            // whole; damaged; damaged, and the unit behind it as well
            for damaged in 0..3 {
                let mut dump = dump.clone();
                if damaged > 0 {
                    dump[core].0.clone_from(&broken);
                }
                if damaged > 1 {
                    dump[core + 1].0[3] ^= 1;
                }
                let (split, thd, core) = split("frame", &joined(&dump)).unwrap();
                let (want_thd, want_core) = streams(&dump);
                assert!(thd == want_thd && core == want_core, "{name}: {damaged}");
                assert_eq!(split.stray_bytes, 0, "{name}: {damaged}");
                assert_eq!(split.damaged_units, u64::from(damaged > 1), "{name}");
            }
        }
    }

    /// Nor is it an access unit where the length read from it leads, over
    /// whole units, to where one begins.
    #[test]
    fn r19_p11_a_core_frame_that_leads_to_a_unit_as_one_is_a_core_frame() {
        let units = units_of("authored-scene.mlp");
        let mut broken = frame_like_a_unit(&config_of(&units));
        broken[2000] ^= 1;
        let over = 5870 - broken.len();
        let met = (1..units.len() - 60).find(|&k| {
            let ends = units[k..].iter().scan(0, |end, (unit, _)| {
                *end += unit.len();
                Some(*end)
            });
            !units[k].1 && ends.take_while(|&end| end <= over).last() == Some(over)
        });
        let k = met.expect("units of 3 310 bytes together");
        let mut dump: Vec<_> = units.into_iter().map(|(unit, _)| (unit, false)).collect();
        dump[k].0[3] ^= 1;
        dump.insert(k, (broken, true));
        let (split, thd, core) = split("leads", &joined(&dump)).unwrap();
        let (want_thd, want_core) = streams(&dump);
        assert!(thd == want_thd && core == want_core);
        assert_eq!((split.stray_bytes, split.damaged_units), (0, 1));
    }

    /// Bytes that open like a core frame, whose CRC does not hold and behind
    /// which nothing goes on, are none; nor is a frame whose damaged length
    /// leads over whole units.
    #[test]
    fn r19_p11_the_header_of_a_core_frame_alone_is_none() {
        let mut junk = [0xAA; 2572];
        junk[..6].copy_from_slice(&[0x0B, 0x77, 0, 0, 0x24, 0x40]);
        junk[2560..].copy_from_slice(b"JUNKJUNKJUNK");
        for name in STREAMS {
            let mut units = units_of(name);
            units.truncate(300);
            let dump = dump_of(&units);
            let (want_thd, want_core) = streams(&dump);
            for at in [0, 20, 25, dump.len()] {
                let bytes = [&joined(&dump[..at]), &junk[..], &joined(&dump[at..])].concat();
                let (split, thd, core) = split("junk", &bytes).unwrap();
                assert!(thd == want_thd && core == want_core, "{name}: {at}");
                assert_eq!(split.stray_bytes as usize, junk.len(), "{name}: {at}");
            }
        }
    }

    /// `len` bytes that open like an AC-3 frame of 32 or 640 kbit/s, 128 or
    /// 2 560 bytes, and hold nothing of one, nor pass for an access unit.
    fn no_frame(len: usize) -> Vec<u8> {
        let mut bytes = vec![0xAA; len];
        let rate = if len == 128 { 0 } else { 0x24 };
        bytes[..6].copy_from_slice(&[0x0B, 0x77, 0, 1, rate, 0x40]);
        bytes
    }

    /// A header behind it that is none of a frame either proves nothing of
    /// such bytes, however many there are in a row.
    #[test]
    fn r19_p11_the_headers_of_core_frames_do_not_prove_each_other() {
        let end = b"JUNKJUNKJUNK";
        let two = [&no_frame(2560), &no_frame(2560)[..6], end].concat();
        let many = [&no_frame(128).repeat(50)[..], end].concat();
        for name in STREAMS {
            let mut units = units_of(name);
            units.truncate(300);
            let dump = dump_of(&units);
            let (want_thd, want_core) = streams(&dump);
            for junk in [&two, &many] {
                for at in [0, 20, 25, dump.len()] {
                    let bytes = [&joined(&dump[..at]), &junk[..], &joined(&dump[at..])].concat();
                    let (split, thd, core) = split("prove", &bytes).unwrap();
                    let at = format!("{name}: {} at {at}", junk.len());
                    assert!(thd == want_thd && core == want_core, "{at}");
                    assert_eq!(split.stray_bytes as usize, junk.len(), "{at}");
                }
            }
            // nor does the end of the dump, behind bytes that are none
            let bytes = [joined(&dump), no_frame(128).repeat(50)].concat();
            let (split, thd, core) = split("prove", &bytes).unwrap();
            assert!(thd == want_thd && core == want_core, "{name}");
            assert_eq!(split.stray_bytes, 6400, "{name}");
        }
    }

    /// Nor do they behind one unit whose header passes: one of them is passed
    /// over, and the next one ends it.
    #[test]
    fn r19_p11_core_frames_that_do_not_hold_are_not_units_that_do() {
        for name in STREAMS {
            let mut units = units_of(name);
            units.truncate(300);
            let k = (30..).find(|&k| !units[k].1).unwrap();
            let bytes = [
                &joined(&units[..k])[..],
                &no_frame(2560),
                &units[k].0,
                &no_frame(128).repeat(10),
                b"JUNKJUNKJUNK",
                &joined(&units[k + 1..]),
            ]
            .concat();
            let (split, thd, core) = split("ten", &bytes).unwrap();
            assert!(thd == joined(&units) && core.is_empty(), "{name}");
            assert_eq!(split.stray_bytes, 2560 + 1280 + 12, "{name}");
        }
    }

    /// A core frame that is cut has a length that leads over the units behind
    /// it, and may lead to where another begins. It takes none of them along,
    /// be the frame before it as long as it was or not.
    #[test]
    fn r19_p11_a_cut_core_frame_takes_no_units_along() {
        let (mut met, mut over_major) = (0, 0);
        for name in STREAMS {
            let mut units = units_of(name);
            units.truncate(300);
            for major in [false, true] {
                let hit = (1..200).find_map(|k| {
                    (1..30).find_map(|n| {
                        let behind = &units[k..k + n];
                        let len = joined(behind).len();
                        ((1000..2500).contains(&len)
                            && behind.iter().any(|(_, sync)| *sync) == major)
                            .then(|| (k, 2560 - len))
                    })
                });
                let Some((k, left)) = hit else {
                    continue;
                };
                met += 1;
                over_major += usize::from(major);
                for before in [frames().remove(0), with_crc(no_frame(2560))] {
                    let bytes = [
                        &before[..],
                        &joined(&units[..k]),
                        &with_crc(no_frame(2560))[..left],
                        &joined(&units[k..]),
                    ]
                    .concat();
                    let (split, thd, core) = split("cut", &bytes).unwrap();
                    let at = format!("{name}: {k}, {left}, {}", before.len());
                    assert!(thd == joined(&units) && core == before, "{at}");
                    assert_eq!(split.stray_bytes as usize, left, "{at}");
                }
            }
        }
        assert!(met > 4 && over_major > 0, "{met}, {over_major}");
    }

    /// Damage to a core frame does not cost a damaged access unit near it:
    /// the stream goes on over the frame.
    #[test]
    fn r19_p11_a_damaged_core_frame_costs_no_damaged_unit() {
        for name in STREAMS {
            let mut units = units_of(name);
            units.truncate(300);
            let dump = dump_of(&units);
            let core = (20..).find(|&k| dump[k].1).unwrap();
            let last = dump[core].0.len() - 9;
            // units between the two
            for between in 0..6 {
                let mut dump = dump.clone();
                dump[core].0[last] ^= 1;
                dump[core - 1 - between].0[3] ^= 1;
                let (split, thd, core) = split("near", &joined(&dump)).unwrap();
                let (want_thd, want_core) = streams(&dump);
                assert!(thd == want_thd && core == want_core, "{name}: {between}");
                assert_eq!((split.stray_bytes, split.damaged_units), (0, 1));
            }
        }
    }

    /// Whether a stream begins inside some bytes is the same asked anew or
    /// after other questions, and what has been looked at is not again.
    #[test]
    fn r19_p11_what_begins_nowhere_is_looked_at_once() {
        let name = "truehd-20-44k.thd";
        let units = units_of(name);
        let config = config_of(&units);
        let bytes = [
            joined(&units[..12]),
            no_frame(2560),
            joined(&units[12..14]),
            with_crc(no_frame(128)),
            vec![0; 900],
        ]
        .concat();
        let is_apart = |clear: &Cell<_>, at: usize, len: usize| {
            let dump = Dump {
                buf: &bytes,
                last: true,
                config: Some(&config),
                clear,
            };
            dump.is_apart(at, at + len)
        };
        let kept = Cell::new((0, 0));
        // onwards, as the walk does, and to and fro
        let there = (0..bytes.len()).step_by(7);
        let back = (0..bytes.len()).rev().step_by(131);
        for at in there.chain(back) {
            for len in [2560, 90, 700, 6000] {
                let apart = is_apart(&kept, at, len);
                let (first, next) = kept.get();
                assert!(first <= at + 1 && next > at, "{at}, {len}");
                let anew = Cell::new((0, 0));
                assert_eq!(apart, is_apart(&anew, at, len), "{at}, {len}");
                assert!(next >= anew.get().1, "{at}, {len}");
            }
        }
    }

    /// Nor does what was looked at before more of the dump was read stand for
    /// what is at the same place then: here a damaged core frame, and once it
    /// is written a cut one that leads over a unit.
    #[test]
    fn r19_p11_what_was_looked_at_is_not_what_is_read_next() {
        let units = units_of("truehd-20-44k.thd");
        // one longer than the one before it
        let k = (2..).find(|&k| units[k].0.len() > units[k - 1].0.len());
        let k = k.unwrap();
        let cut = &with_crc(no_frame(2560))[..2560 - units[k].0.len()];
        let rest = [&units[k..], &units[..]].concat();
        let rest = joined(&rest).repeat(WINDOW / joined(&units).len() + 1);
        let bytes = [&no_frame(2560)[..], &units[k - 1].0, cut, &rest].concat();
        let (split, thd, core) = split("next", &bytes).unwrap();
        assert!(thd == [&units[k - 1].0[..], &rest].concat() && core == no_frame(2560));
        assert_eq!(split.stray_bytes as usize, cut.len());
    }

    /// The check the walk makes of every unit comes to what the parser finds:
    /// at every offset of a dump, and with every bit of a header flipped.
    #[test]
    fn r19_p11_the_quick_check_of_a_header_is_the_one_of_the_parser() {
        for name in STREAMS {
            let mut units = units_of(name);
            units.truncate(200);
            let config = config_of(&units);
            let bytes = joined(&dump_of(&units));
            let check = |buf: &[u8], at: usize| {
                let dump = Dump {
                    buf,
                    last: true,
                    config: Some(&config),
                    clear: &Cell::new((0, 0)),
                };
                let sound = dump.sound(at).is_some();
                assert_eq!(dump.is_sound(at), sound, "{name}: {at}");
                usize::from(sound)
            };
            let met: usize = (0..=bytes.len()).map(|at| check(&bytes, at)).sum();
            assert!(met >= units.len(), "{name}: {met}");
            for (unit, _) in &units[..40] {
                assert_eq!(check(unit, 0), 1, "{name}");
                for bit in 0..8 * unit.len().min(48) {
                    let mut unit = unit.clone();
                    unit[bit / 8] ^= 0x80 >> (bit % 8);
                    check(&unit, 0);
                    // and with the parity of the header put right again
                    unit[3] ^= if (bit / 4).is_multiple_of(2) {
                        0x80 >> (bit % 8) >> 4
                    } else {
                        0x80 >> (bit % 8)
                    };
                    check(&unit, 0);
                }
            }
        }
    }

    /// The unit behind a major sync is held to what that major sync says, not
    /// to what the one before it did.
    #[test]
    fn r19_p11_a_unit_is_read_with_the_major_sync_before_it() {
        let (one, two) = (units_of("truehd-20-44k.thd"), units_of("truehd-51-88k.thd"));
        let (old, new) = (config_of(&one), config_of(&two));
        assert!(old.substreams < new.substreams);
        let mut units = [&one[..30], &two[..60]].concat();
        // of the first unit behind the new major sync, the header passes the
        // old check and not the new one
        let unit = &mut units[31].0;
        let passes = |unit: &[u8], config| {
            let parsed = AccessUnit::parse(unit, Some(config));
            parsed.is_ok_and(|(unit, _)| unit.header_parity_ok)
        };
        let nibble = (0..16).find(|nibble| {
            unit[3] = unit[3] & 0xF0 | nibble;
            passes(unit, &old)
        });
        assert!(nibble.is_some() && !passes(unit, &new));
        let (split, thd, _) = split("change", &joined(&units)).unwrap();
        assert!(thd == joined(&units));
        assert_eq!((split.stray_bytes, split.damaged_units), (0, 1));
    }

    /// At the end of a dump a length that goes past it is a cut unit behind
    /// two whole ones, not by itself: bytes of neither stream that lead there
    /// are none.
    #[test]
    fn r19_p11_a_length_past_the_end_is_no_stream_that_goes_on() {
        let mut linked = [0xAA; 32];
        linked[..2].copy_from_slice(&[0x00, 0x10]);
        let mut far = [0x55; 90];
        far[..2].copy_from_slice(&[0x3F, 0xFF]);
        for name in STREAMS {
            let mut units = units_of(name);
            units.truncate(40);
            let whole = joined(&units);
            for between in 0..4 {
                let behind = &units[41 - 4..][..between];
                let bytes = [&whole, &linked[..], &joined(behind), &far].concat();
                let (split, thd, _) = split("past", &bytes).unwrap();
                // two units whose headers pass are a stream that goes on
                let kept = if between < 2 { &[][..] } else { &linked };
                assert!(
                    thd == [&whole, kept, &joined(behind)].concat(),
                    "{name}: {between}"
                );
                let left_out = linked.len() - kept.len() + far.len();
                assert_eq!(split.stray_bytes as usize, left_out, "{name}: {between}");
            }
        }
    }

    /// A file in which no major sync holds is no TrueHD stream, however many
    /// lengths there are in it.
    #[test]
    fn r19_p11_lengths_alone_are_no_stream() {
        let lengths = [
            0x30, 0x08, 0x11, 0x22, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12,
        ]
        .repeat(64);
        let core = frames().concat();
        for bytes in [&lengths, &core, &[&core[..], &lengths].concat()] {
            let e = split("lengths", bytes).unwrap_err();
            assert!(format!("{e:#}").contains("no TrueHD access unit"), "{e:#}");
        }
    }

    /// What is left behind a whole unit is a cut one where it begins as a
    /// frame or an access unit does and the rest of it is not there: not
    /// where the size alone is damaged, and not where it is no unit.
    #[test]
    fn r19_p1_what_is_left_of_a_dump_is_told_from_a_cut_unit() {
        let units = fixture("truehd-51-88k.thd");
        let ec3 = fixture("authored-scene.ec3");
        let n = core_len(&ec3, 0).unwrap();
        for left in [&ec3[..n - 5], &ec3[..100], &ec3[..7], &ec3[..2], &ec3[..1]] {
            assert!(
                begins_a_unit(&units, left),
                "{} bytes of a frame",
                left.len()
            );
        }
        let next = truehd_len(&units, 0).unwrap();
        for len in [next - 2, 40, 5] {
            assert!(begins_a_unit(&units, &units[..len]), "{len} of a unit");
        }
        // a frame whose size is damaged, with a whole one or a unit behind it
        let mut damaged = ec3[..n].to_vec();
        damaged[2] |= 7;
        damaged[3] = 0xFF;
        assert!(
            begins_a_unit(&units, &damaged),
            "a cut frame for all it says"
        );
        for behind in [&ec3[..n], &units[..next]] {
            let left = [&damaged, behind].concat();
            assert!(core_len(&left, 0).unwrap() > left.len());
            assert!(!begins_a_unit(&units, &left));
        }
        // or with units behind it that hold no major sync: two and more whose
        // checks hold, up to the end
        let mut extractor = Extractor::new();
        extractor.push(&units);
        let (found, 0) = extractor.finish().unwrap() else {
            panic!("a whole stream")
        };
        let plain: Vec<&[u8]> = found
            .iter()
            .rev()
            .take_while(|unit| !unit.has_major_sync)
            .map(|unit| &unit.bytes[..])
            .collect();
        let before = &units[..units.len() - plain.iter().map(|unit| unit.len()).sum::<usize>()];
        let damaged = &damaged[..40];
        for count in 1..4 {
            let behind: Vec<u8> = plain[..count]
                .iter()
                .rev()
                .copied()
                .flatten()
                .copied()
                .collect();
            let left = [damaged, &behind].concat();
            assert!(core_len(&left, 0).unwrap() > left.len());
            assert_eq!(begins_a_unit(before, &left), count < 2, "{count} units");
            let cut = &left[..left.len() - 2];
            assert!(begins_a_unit(before, cut), "{count} units, cut");
            // where the check of one does not hold, those behind it are left
            let mut at = damaged.len();
            for bad in 0..count {
                let mut left = left.clone();
                left[at] ^= 0x10;
                assert_eq!(
                    begins_a_unit(before, &left),
                    count - bad < 3,
                    "{count} units, number {bad} damaged"
                );
                at += plain[count - 1 - bad].len();
            }
        }
        for left in [
            &[0; 1][..],
            &[0; 30],
            &[1; 64],
            b"TAG a tag behind the last unit",
        ] {
            assert!(!begins_a_unit(&units, left), "{left:?}");
        }
    }

    /// Bytes, and then a read that fails.
    struct Breaks(std::io::Cursor<Vec<u8>>);

    impl Read for Breaks {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            match self.0.read(buf)? {
                0 => Err(std::io::Error::other("the disk is gone")),
                n => Ok(n),
            }
        }
    }

    /// Input that cannot be read further is the error of the run: what was
    /// split is kept as partial, and nothing is where nothing was.
    #[test]
    fn r19_p1_a_read_that_fails_leaves_the_old_file_and_what_was_split() {
        let dir = std::env::temp_dir().join(format!("oadec-demux-read-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let out = dir.join("out.thd");
        let partial = dir.join("out.partial.thd");
        std::fs::write(&out, b"old").unwrap();
        for units in [0, 5] {
            let stream: Vec<u8> = joined(&units_of("truehd-20-44k.thd")[..units]);
            let input = Breaks(std::io::Cursor::new(stream.clone()));
            let guard = OutputGuard::default();
            let e = demux(input, &guard, Path::new("in"), &out, None).unwrap_err();
            assert!(format!("{e:#}").contains("the disk is gone"), "{e:#}");
            assert_eq!(std::fs::read(&out).unwrap(), b"old");
            assert_eq!(partial.exists(), units > 0);
            if units > 0 {
                assert_eq!(std::fs::read(&partial).unwrap(), stream);
            }
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }
}

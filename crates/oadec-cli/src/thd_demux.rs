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

use std::fs::File;
use std::io::{Read, Write};
use std::path::Path;

use anyhow::{Context, Result, bail};
use oadec_bits::{CRC8_SUBSTREAM, CRC8_SUBSTREAM_INIT, xor_bytes};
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
        if let Some(len) = core_len(self.buf, at) {
            let end = at + len;
            let taken = if after_unit {
                self.is_unit(end) || self.core_holds(at, len) || self.is_apart(at, end)
            } else {
                self.core_holds(at, len) || self.goes_on(end)
            };
            return taken.then_some((Unit::Core(len), false));
        }
        let len = truehd_len(self.buf, at)?;
        let end = at + len;
        let damaged = !holds && self.sound(at).is_none();
        let mut next_holds = false;
        let taken = if !after_unit {
            self.begins(at)
        } else if damaged {
            self.leads_on(at)
        } else {
            next_holds = self.sound(end).is_some();
            next_holds || self.is_unit(end) || self.is_apart(at, end)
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

    /// Whether a unit whose header holds is at `at`, or the end of the dump.
    fn is_unit(&self, at: usize) -> bool {
        at == self.buf.len() || core_len(self.buf, at).is_some() || self.sound(at).is_some()
    }

    /// Whether the dump holds all of the core frame of `len` bytes at `at`
    /// and its CRC holds.
    fn core_holds(&self, at: usize, len: usize) -> bool {
        let frame = self.buf.get(at..at + len);
        frame.is_some_and(|frame| FrameHeader::parse(frame).is_ok_and(|h| crc_ok(frame, &h)))
    }

    /// Whether neither stream begins inside `at..end`.
    fn is_apart(&self, at: usize, end: usize) -> bool {
        !(at + 1..end.min(self.buf.len())).any(|at| {
            self.begins(at) || core_len(self.buf, at).is_some_and(|len| self.core_holds(at, len))
        })
    }

    /// Whether the length at `at`, or that and those of up to three units
    /// more, all of them damaged, lead to where the stream goes on.
    fn leads_on(&self, at: usize) -> bool {
        let mut end = at;
        for _ in 0..4 {
            match truehd_len(self.buf, end) {
                Some(len) if end + len <= self.buf.len() => end += len,
                _ => return false,
            }
            if self.goes_on(end) {
                return self.is_apart(at, end);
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
                            && segment.split_last_chunk().is_some_and(|(data, check)| {
                                let crc = CRC8_SUBSTREAM.update_bytes(CRC8_SUBSTREAM_INIT, data);
                                *check == [xor_bytes(data) ^ PARITY_XOR, crc]
                            })
                    })
        })
    }

    /// Whether the stream goes on from `at`: with a core frame, or with access
    /// units whose headers hold up to a major sync, [`SURE`] of them, or the
    /// end of the dump, be it inside a unit after two of them.
    fn goes_on(&self, mut at: usize) -> bool {
        for units in 0..SURE {
            if at == self.buf.len() {
                return self.last;
            }
            if core_len(self.buf, at).is_some() {
                return true;
            }
            match self.sound(at) {
                Some((unit, _)) if unit.major_sync.is_some() => return true,
                Some((unit, _)) => at += unit.header.length_bytes(),
                None => {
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
    let head = buf.get(at..)?;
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
    loop {
        let unread_from = buf.len() - pos;
        while !eof && buf.len() - pos < WINDOW {
            buf.drain(..pos);
            pos = 0;
            let mut chunk = vec![0u8; WINDOW];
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
    let ac3 = ac3.map(|w| w.finish(cut)).transpose();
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
            let mut dump = dump_of(&units);
            let last = dump[25].0.len() - 1;
            dump[25].0[last] ^= 0x01;
            let bytes = [&joined(&dump[..25]), &b"a tag"[..], &joined(&dump[25..])].concat();
            let (split, thd, core) = split("again", &bytes).unwrap();
            let left_out = 5 + dump.remove(25).0.len();
            let (want_thd, want_core) = streams(&dump);
            assert!(thd == want_thd && core == want_core, "{name}");
            assert_eq!(split.stray_bytes as usize, left_out, "{name}");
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

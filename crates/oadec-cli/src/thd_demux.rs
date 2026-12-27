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

// A command that prints as it goes and is not offered as a call.
#![allow(clippy::print_stdout, clippy::print_stderr)]

use std::fs::File;
use std::io::{Read, Write};
use std::path::Path;

use anyhow::{Context, Result, bail};
use oadec_eac3::FrameHeader;
use oadec_engine::output::{Cut, NewFile, OutputGuard, access_units_end_short};
use oadec_truehd::{AuHeader, Extractor, MajorSync};

/// Read window. Large enough for any access unit or syncframe with room to
/// look one unit ahead.
const WINDOW: usize = 1 << 20;

/// The sync word of an AC-3 or E-AC-3 frame.
const SYNC: [u8; 2] = [0x0B, 0x77];
/// Bytes of access units after a major sync past which a stream has none for
/// longer than any does.
const LONGEST_INTERVAL: usize = 4 << 20;

/// What the walk found at one position.
enum Unit {
    Core(usize),
    TrueHd(usize),
}

/// The unit at `at`, if the bytes there are one.
///
/// A core frame is taken only when the position after it also parses, so an
/// access unit that happens to open with the AC-3 sync word is not mistaken
/// for one.
fn unit_at(buf: &[u8], at: usize, last: bool) -> Option<Unit> {
    if let Some(len) = core_len(buf, at)
        && (at + len == buf.len() || (last && at + len > buf.len()) || follows(buf, at + len))
    {
        return Some(Unit::Core(len));
    }
    let len = truehd_len(buf, at)?;
    Some(Unit::TrueHd(len))
}

/// Whether something parses at `at`, used as the one-unit lookahead.
fn follows(buf: &[u8], at: usize) -> bool {
    core_len(buf, at).is_some() || truehd_len(buf, at).is_some()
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
#[derive(Debug, Default)]
pub struct Split {
    pub access_units: u64,
    pub core_frames: u64,
    pub truehd_bytes: u64,
    pub core_bytes: u64,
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
    demux(input, &guard, path, truehd, core)
}

/// [`run`] on `input`, the open file at `path`.
fn demux(
    mut input: impl Read,
    guard: &OutputGuard,
    path: &Path,
    truehd: &Path,
    core: Option<&Path>,
) -> Result<()> {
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
    // the access units since the last major sync
    let mut units = Vec::new();
    loop {
        if !eof && buf.len() - pos < WINDOW {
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
        match unit_at(&buf, pos, eof) {
            Some(Unit::Core(len)) if pos + len <= buf.len() => {
                if let Some(w) = ac3.as_mut() {
                    w.write_all(&buf[pos..pos + len])?;
                }
                s.core_frames += 1;
                s.core_bytes += len as u64;
                pos += len;
                after_unit = true;
            }
            Some(Unit::TrueHd(len)) if pos + len <= buf.len() => {
                let unit = &buf[pos..pos + len];
                thd.write_all(unit)?;
                if MajorSync::pattern_at(&unit[4..]).is_some() || units.len() > LONGEST_INTERVAL {
                    units.clear();
                }
                units.extend_from_slice(unit);
                s.access_units += 1;
                s.truehd_bytes += len as u64;
                pos += len;
                after_unit = true;
            }
            // a unit that runs past the window: read more, unless there is no
            // more to read, in which case the tail is short
            Some(_) if !eof => continue,
            _ => {
                if eof && after_unit && begins_a_unit(&units, &buf[pos..]) {
                    cut = Some(Cut::Input);
                }
                after_unit = false;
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
    if s.stray_bytes > 0 {
        println!("{} bytes belonged to neither stream", s.stray_bytes);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A TrueHD access unit of `len` bytes whose payload cannot be mistaken
    /// for a syncframe.
    fn au(len: usize) -> Vec<u8> {
        let words = (len / 2) as u16;
        let mut v = vec![0u8; len];
        v[0] = 0x30 | (words >> 8) as u8;
        v[1] = (words & 0xFF) as u8;
        v[2] = 0x11;
        v[3] = 0x22;
        v
    }

    #[test]
    fn a_unit_is_recognised_by_its_own_length() {
        let a = au(64);
        assert!(matches!(unit_at(&a, 0, true), Some(Unit::TrueHd(64))));
        // an access unit that opens with the AC-3 sync word is still an
        // access unit when nothing parses after the frame it would imply
        let mut b = au(64);
        b[0] = 0x0B;
        b[1] = 0x77;
        assert!(!matches!(unit_at(&b, 0, false), Some(Unit::Core(_))));
    }

    #[test]
    fn a_run_of_units_splits_without_leftovers() {
        let mut stream = Vec::new();
        let mut expect_thd = Vec::new();
        for i in 0..16usize {
            let a = au(32 + i * 2);
            expect_thd.extend_from_slice(&a);
            stream.extend_from_slice(&a);
        }
        // files of this process alone: two runs of the suite at once wrote
        // over each other's when the names were the same for every run
        let dir = std::env::temp_dir();
        let src = dir.join(format!("oadec-demux-src-{}.bin", std::process::id()));
        let out = dir.join(format!("oadec-demux-out-{}.thd", std::process::id()));
        std::fs::write(&src, &stream).expect("write the source");
        run(&src, &out, None).expect("split");
        assert_eq!(std::fs::read(&out).expect("read the output"), expect_thd);
        let _ = std::fs::remove_file(&src);
        let _ = std::fs::remove_file(&out);
    }

    /// What is left behind a whole unit is a cut one where it begins as a
    /// frame or an access unit does and the rest of it is not there: not
    /// where the size alone is damaged, and not where it is no unit.
    #[test]
    fn r19_p1_what_is_left_of_a_dump_is_told_from_a_cut_unit() {
        let fixture = |name: &str| {
            let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
            std::fs::read(dir.join(name)).unwrap()
        };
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
            let stream = au(64).repeat(units);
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

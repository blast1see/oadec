//! What a pipe can make the reader hold: files that go to every limit at
//! once, read by a process of its own whose memory the system counts.
//!
//! The process is this test binary again: [`the_reader`] reads its standard
//! input where [`READER`] is set, and is no test of its own otherwise.

mod common;

use std::io::{Read, Write};
use std::process::{Command, Stdio};

use common::*;
use oadec_mp4::{Demux, limits};

/// The variable that makes [`the_reader`] read.
const READER: &str = "OADEC_MP4_MEMORY_READER";

/// What a process that reads a track may hold, all of it counted.
const PEAK: u64 = 32 << 20;

/// The most memory process `pid` has held so far: the high-water mark of its
/// resident set on Linux; on Windows the larger of its peak working set and
/// of its peak private bytes, which count what was set aside and not used.
/// `None` where neither can be asked.
fn peak_bytes(pid: u32) -> Option<u64> {
    if cfg!(target_os = "linux") {
        let status = std::fs::read_to_string(format!("/proc/{pid}/status")).ok()?;
        let kib = status.lines().find_map(|l| l.strip_prefix("VmHWM:"))?;
        let kib: u64 = kib.trim().trim_end_matches("kB").trim().parse().ok()?;
        Some(kib << 10)
    } else if cfg!(windows) {
        let ask = format!(
            "$p = Get-Process -Id {pid}; [Math]::Max($p.PeakWorkingSet64, $p.PeakPagedMemorySize64)"
        );
        let said = Command::new("powershell")
            .args(["-NoProfile", "-NonInteractive", "-Command", &ask])
            .output()
            .ok()?;
        String::from_utf8_lossy(&said.stdout).trim().parse().ok()
    } else {
        None
    }
}

/// Reads track 1 of the standard input to its end, and says how long it was.
#[test]
fn the_reader() {
    if std::env::var_os(READER).is_none() {
        return;
    }
    let demux = Demux::probe(std::io::stdin().lock()).expect("it opens");
    let key = demux.tracks()[0].key();
    let mut reader = demux.select(key).expect("it is read");
    let (mut buf, mut bytes) = (vec![0; 1 << 16], 0);
    loop {
        match reader.read(&mut buf).expect("it is sound") {
            0 => break,
            n => bytes += n,
        }
    }
    println!("bytes {bytes}.");
}

/// The most memory it takes to read `file` from a pipe, whose track 1 is
/// `bytes` long; asked for when all is read and before the pipe is closed.
fn peak_of(file: &[u8], bytes: usize) -> Option<u64> {
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "the_reader", "--nocapture", "--test-threads=1"])
        .env(READER, "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut pipe = child.stdin.take().unwrap();
    // a reader that stopped is found by what it says
    let _ = pipe.write_all(file);
    let peak = peak_bytes(child.id());
    drop(pipe);
    let out = child.wait_with_output().unwrap();
    let said = String::from_utf8_lossy(&out.stdout);
    assert!(said.contains(&format!("bytes {bytes}.")), "{said}");
    peak
}

/// A `trak` of the id `id` with nothing to read but what it makes a reader
/// hold: a name and a language that are no text, and `more` in its `stsd`.
fn full_of(id: u32, count: usize, more: usize) -> Trak {
    let mut trak = Trak::new(id, b"mlpa", &vec![8; count], count.max(1));
    trak.hdlr = hdlr(b"soun", &[0xff; limits::NAME]);
    trak.in_mdia = full(b"elng", 0, 0, &[0xff; limits::NAME]);
    if more > 0 {
        let boxes = bx(b"free", &vec![0; more]);
        trak.stsd = stsd(&[bx(b"mlpa", &sound(0, 1, &boxes))]);
    }
    trak
}

#[test]
fn a_pipe_makes_the_reader_hold_only_so_much() {
    if !cfg!(any(target_os = "linux", windows)) {
        eprintln!("the memory of a process cannot be asked for here");
        return;
    }
    // a table whose last page has one entry, in every track there may be
    let page = limits::PAGE / 4 + 1;
    let mut pages: Vec<Trak> = (1..=255).map(|id| full_of(id, page, 0)).collect();
    pages.push(full_of(256, 0, 5 << 20));
    // one table of nearly all that is held, and one box of nearly all that
    // is read
    let most = limits::TABLES as usize / 4 - 100;
    let mut one = Trak::new(1, b"mlpa", &vec![8; most], most);
    one.tkhd = tkhd(1);
    let mut two = full_of(2, 0, (limits::METADATA - (16 << 10)) as usize);
    (two.hdlr, two.in_mdia) = (hdlr(b"soun", b""), vec![]);
    for (name, traks, count) in [("pages", pages, page), ("boxes", vec![one, two], most)] {
        let media = unit(8, true, 0).repeat(count);
        // and a fragment as large as one may be behind them
        let samples = (limits::FRAGMENT as usize - 200) / 4;
        let run = trun(&vec![8; samples], Some(0), 0);
        let behind = fragment(
            |base| {
                let mut run = run.clone();
                run[16..20].copy_from_slice(&(base as u32).to_be_bytes());
                vec![[tfhd(1, FROM_MOOF, &[]), run].concat()]
            },
            &unit(8, true, 0).repeat(samples),
        );
        let file = [first(&traks, &mvex(&[[1, 1, 40, 0]]), &media), behind].concat();
        let peak = peak_of(&file, 8 * (count + samples)).expect("the memory of the process");
        eprintln!(
            "{name}: {:.1} MiB at most",
            peak as f64 / f64::from(1 << 20)
        );
        assert!(peak <= PEAK, "{name}: {} MiB at most", peak >> 20);
    }
}

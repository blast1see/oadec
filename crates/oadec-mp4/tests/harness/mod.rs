//! Reads a file every way there is and holds the ways to one answer.
#![allow(dead_code)]

use std::io::{Cursor, Read};

use oadec_mp4::{Demux, Ending, Error, Fault, Mark, Summary, Timing, TrackReader};

/// An input that hands over at most `most` bytes a read.
#[derive(Debug)]
pub struct Pieces<'a> {
    pub bytes: &'a [u8],
    pub most: usize,
}

impl Read for Pieces<'_> {
    fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
        let n = self.most.min(out.len()).min(self.bytes.len());
        out[..n].copy_from_slice(&self.bytes[..n]);
        self.bytes = &self.bytes[n..];
        Ok(n)
    }
}

/// What a track gave.
#[derive(Debug)]
pub struct Told {
    pub bytes: Vec<u8>,
    /// The errors on the way, the one it ended with last.
    pub errors: Vec<Error>,
    pub clean: bool,
    pub summary: Summary,
    pub timing: Timing,
    pub marks: Vec<Mark>,
    /// How far into the file the reader has come.
    pub place: u64,
}

impl Told {
    /// The faults of a track that ran to a clean end past them.
    pub fn faults(&self) -> Vec<Fault> {
        assert!(self.clean, "{:?}", self.errors);
        self.errors.iter().map(fault).collect()
    }

    /// The end of a cut input.
    pub fn cut_at(&self) -> u64 {
        assert!(!self.clean);
        match self.errors.last() {
            Some(Error::Cut { offset }) => *offset,
            other => panic!("not cut: {other:?}"),
        }
    }
}

pub fn fault(error: &Error) -> Fault {
    match error {
        Error::Damaged { fault, .. } => *fault,
        other => panic!("not damage: {other}"),
    }
}

pub fn drain<R: Read>(reader: &mut TrackReader<R>, size: usize) -> Told {
    let mut bytes = Vec::new();
    let mut errors = Vec::new();
    let mut buf = vec![0; size];
    loop {
        match reader.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => bytes.extend_from_slice(&buf[..n]),
            Err(e) => {
                let error = Error::of(&e).expect("an error of the reader").clone();
                let resumes = matches!(error, Error::Damaged { resumes: true, .. });
                errors.push(error);
                if !resumes {
                    break;
                }
            }
        }
    }
    let clean = matches!(reader.ending(), Some(Ending::Clean));
    assert_eq!(reader.summary().bytes, bytes.len() as u64);
    // an end is an end, however often it is asked for
    let again = reader.read(&mut buf);
    assert_eq!(again.is_ok_and(|n| n == 0), clean);
    Told {
        bytes,
        errors,
        clean,
        summary: reader.summary().clone(),
        timing: reader.timing().clone(),
        marks: reader.take_marks().collect(),
        place: reader.input_offset(),
    }
}

fn select<R: Read>(demux: Demux<R>, id: u32) -> Result<TrackReader<R>, Error> {
    let key = demux
        .tracks()
        .iter()
        .find(|track| track.id == id)
        .expect("the track is in the list")
        .key();
    demux.select(key)
}

/// Track `id` of `file`, or why it does not open: the same from a pipe
/// in pieces of any size, from a file that seeks, and into buffers of any
/// size.
pub fn open(file: &[u8], id: u32) -> Result<Told, Error> {
    let seeking = Demux::probe_seekable(Cursor::new(file))
        .and_then(|demux| select(demux, id))
        .map(|mut reader| drain(&mut reader, 1 << 16));
    for (most, size) in [(1, 257), (257, 1), (1 << 16, 1 << 17)] {
        if file.len() * 8 > (1 << 20) * most.min(size) {
            continue;
        }
        let forward = Demux::probe(Pieces { bytes: file, most })
            .and_then(|demux| select(demux, id))
            .map(|mut reader| drain(&mut reader, size));
        // but for the errors of an input that cannot go back
        if matches!(forward, Err(Error::MovieAfterMedia)) {
            continue;
        }
        assert_eq!(format!("{seeking:?}"), format!("{forward:?}"));
    }
    seeking
}

pub fn read(file: &[u8], id: u32) -> Told {
    open(file, id).expect("the track opens")
}

/// The error an input is refused with, by either way in.
pub fn refused(file: &[u8]) -> Error {
    let seeking = Demux::probe_seekable(Cursor::new(file)).expect_err("refused");
    let bytes = file;
    let forward = Demux::probe(Pieces { bytes, most: 100 }).expect_err("refused");
    if !matches!(forward, Error::MovieAfterMedia) {
        assert_eq!(format!("{seeking:?}"), format!("{forward:?}"));
    }
    seeking
}

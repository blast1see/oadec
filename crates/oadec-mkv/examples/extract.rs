//! Lists the tracks of a Matroska file, or writes one of them as a raw
//! stream.
//!
//! ```text
//! cargo run --release -p oadec-mkv --example extract -- film.mkv
//! cargo run --release -p oadec-mkv --example extract -- film.mkv 2 track.thd
//! cat film.mkv | cargo run --release -p oadec-mkv --example extract -- - 2 track.thd
//! ```
//!
//! What was read, how it ended and what the timestamps say goes to standard
//! error. The exit code is 0 for a track that is whole, 7 for one that is
//! cut or damaged and 2 for one that does not open.

use std::error::Error;
use std::fs::File;
use std::io::{self, Read, Write};
use std::process::ExitCode;
use std::time::Instant;

use oadec_mkv::{Demux, Ending, Error as Stop};

fn run<R: Read>(demux: Demux<R>, rest: &[String]) -> Result<ExitCode, Box<dyn Error>> {
    let [number, out] = rest else {
        for t in demux.tracks() {
            let why = t.unsupported.map_or(String::new(), |why| format!("{why}"));
            println!(
                "{} {:?} {:?} {:?} {:?} default {} enabled {} {why}",
                t.key(),
                t.kind,
                t.codec_id,
                t.language,
                t.name.as_deref().unwrap_or(""),
                t.default,
                t.enabled,
            );
        }
        return Ok(ExitCode::SUCCESS);
    };
    let number: u64 = number.parse()?;
    let track = demux.tracks().iter().find(|t| t.number == number);
    let key = track.ok_or("there is no track of that number")?.key();
    let mut reader = demux.select(key)?;
    let mut out = File::create(out)?;
    let mut buf = vec![0; 1 << 20];
    let started = Instant::now();
    let mut errors = 0;
    loop {
        match reader.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => out.write_all(&buf[..n])?,
            Err(e) => {
                errors += 1;
                eprintln!("{e}");
                if !matches!(Stop::of(&e), Some(Stop::Damaged { resumes: true, .. })) {
                    break;
                }
            }
        }
    }
    let took = started.elapsed().as_secs_f64();
    eprintln!("{:?} in {took:.3} s", reader.summary());
    eprintln!("{:?}", reader.timing());
    let whole = errors == 0 && matches!(reader.ending(), Some(Ending::Clean));
    Ok(ExitCode::from(if whole { 0 } else { 7 }))
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let done = match args.split_first() {
        Some((input, rest)) if input == "-" => Demux::probe(io::stdin().lock())
            .map_err(Into::into)
            .and_then(|demux| run(demux, rest)),
        Some((input, rest)) => File::open(input)
            .map_err(Into::into)
            .and_then(|file| Demux::probe_seekable(file).map_err(Into::into))
            .and_then(|demux| run(demux, rest)),
        None => Err("usage: extract <file or -> [<track number> <output>]".into()),
    };
    done.unwrap_or_else(|error| {
        eprintln!("{error}");
        ExitCode::from(2)
    })
}

//! The decoder held to a reference that shares no code with it.
//!
//! `tools/eac3_reference/reference.py` was written from the text of ETSI TS
//! 102 366 V1.4.1 alone, without access to this crate.
//! `selection.txt` is what it says about cases that between them take every
//! row of its tables; `select_vectors.py` writes the file and describes it.
//! `docs/eac3.md` has what this covers and what it does not.

use crate::bitalloc::{self, AllocParams, DeltaBa};
use crate::dither::Dither;
use crate::frame::{Frame, Noise, Options};
use crate::imdct::Imdct;
use crate::tables;

const SELECTION: &str = include_str!("../../../tools/eac3_reference/selection.txt");

/// The records of one kind, each as its words behind the kind.
fn records(kind: &str) -> impl Iterator<Item = Vec<&'static str>> {
    SELECTION.lines().filter_map(move |line| {
        let mut words = line.split(' ');
        (words.next() == Some(kind)).then(|| words.collect())
    })
}

fn number<T: std::str::FromStr>(word: &str) -> T {
    word.parse()
        .unwrap_or_else(|_| panic!("not a number: {word}"))
}

/// Numbers with a comma between them, `-` for none.
fn list<T: std::str::FromStr>(word: &str) -> Vec<T> {
    word.split(',')
        .filter(|w| *w != "-")
        .map(number::<T>)
        .collect()
}

/// The `f64`s of a word, 16 digits each.
fn reals(word: &str) -> Vec<f64> {
    assert_eq!(word.len() % 16, 0);
    (0..word.len() / 16)
        .map(|i| u64::from_str_radix(&word[16 * i..16 * i + 16], 16).unwrap())
        .map(f64::from_bits)
        .collect()
}

fn exponents(word: &str) -> Vec<u8> {
    word.bytes().map(|b| b - b'a').collect()
}

fn pointers(word: &str) -> Vec<u8> {
    word.chars()
        .map(|c| c.to_digit(16).unwrap() as u8)
        .collect()
}

#[test]
fn the_tables_are_those_of_the_reference() {
    fn of<T: Copy + Into<i64>>(table: &[T]) -> Vec<i64> {
        table.iter().map(|&v| v.into()).collect()
    }
    let mut seen = 0;
    for r in records("table") {
        let name = r[0];
        seen += 1;
        if name == "ATTEN" {
            let expected: Vec<f64> = r[1..].iter().flat_map(|w| reals(w)).collect();
            assert_eq!(expected, tables::SPX_ATTEN.as_flattened(), "{name}");
            continue;
        }
        let expected: Vec<i64> = r[1..].iter().map(|w| number(w)).collect();
        if name == "WINDOW" {
            // printed to five decimals, computed here
            let imdct = Imdct::new();
            assert_eq!(expected.len(), imdct.window().len());
            for (n, (&w, &e)) in imdct.window().iter().zip(&expected).enumerate() {
                assert!((w * 1e5 - e as f64).abs() <= 0.5, "{name} {n}: {w} {e}");
            }
            continue;
        }
        let ours = match name {
            "LATAB" => of(&tables::LATAB),
            "BAPTAB" => of(&tables::BAPTAB),
            "BNDTAB" => of(&tables::BAND_START),
            "BNDSZ" => of(&tables::BAND_SIZE),
            "MASKTAB" => of(&tables::MASKTAB[..253]),
            "HTH0" => of(&tables::HTH[0]),
            "HTH1" => of(&tables::HTH[1]),
            "HTH2" => of(&tables::HTH[2]),
            "SLOWDEC" => of(&tables::SLOW_DECAY),
            "FASTDEC" => of(&tables::FAST_DECAY),
            "SLOWGAIN" => of(&tables::SLOW_GAIN),
            "DBPB" => of(&tables::DB_PER_BIT),
            "FLOOR" => of(&tables::FLOOR),
            "FASTGAIN" => of(&tables::FAST_GAIN),
            "ECPL" => of(&tables::ECPL_SUBBAND_TABLE),
            "CPL_DEFAULT" => of(&tables::DEFAULT_CPL_BAND_STRUCT),
            "SPX_DEFAULT" => of(&tables::DEFAULT_SPX_BAND_STRUCT),
            _ => panic!("a table the test does not know: {name}"),
        };
        assert_eq!(ours, expected, "{name}");
    }
    assert_eq!(seen, 19);
    let mut codes = 0;
    for (code, r) in records("strategy").enumerate() {
        assert_eq!(number::<usize>(r[0]), code);
        assert_eq!(
            tables::FRAME_EXP_STRATEGY[code].to_vec(),
            pointers(r[1]),
            "{code}"
        );
        codes += 1;
    }
    assert_eq!(codes, 32);
}

#[test]
fn the_allocation_is_that_of_the_reference() {
    let mut seen = 0;
    for r in records("alloc") {
        let from: usize = number(r[1]);
        let first: usize = number(r[2]);
        let code: Vec<u8> = r[3..14].iter().map(|w| number(w)).collect();
        let delta = DeltaBa {
            offsets: list(r[14]),
            lengths: list(r[15]),
            values: list(r[16]),
        };
        let (coded, expected) = (exponents(r[17]), pointers(r[18]));
        let end = first + coded.len();
        let mut exps = [0; 256];
        exps[first..end].copy_from_slice(&coded);
        let mut bap = [0; 256];
        bitalloc::compute(
            &AllocParams::from_codes(
                code[1],
                code[2],
                code[3],
                code[4],
                code[5],
                usize::from(code[0]),
            ),
            first,
            end,
            &exps,
            bitalloc::fast_gain(code[8]),
            bitalloc::snr_offset(code[6], code[7]),
            (first > 0).then(|| bitalloc::coupling_leak(code[9], code[10])),
            (!delta.offsets.is_empty()).then_some(&delta),
            false,
            &mut bap,
        );
        assert_eq!(bap[from..end], expected[from - first..], "{}", r[0]);
        seen += 1;
    }
    assert!(seen > 100, "{seen}");
}

#[test]
fn the_inverse_transform_is_that_of_the_reference() {
    let imdct = Imdct::new();
    let mut delay = [0.0; 256];
    let mut before = [0.0; 256];
    let mut seen = [0; 2];
    for r in records("transform") {
        let short = r[1] == "1";
        let coeffs: [f64; 256] = reals(r[2]).try_into().unwrap();
        // the window goes up over the first half and down over the second
        let expected: Vec<f64> = reals(r[3])
            .iter()
            .enumerate()
            .map(|(n, v)| v * imdct.window()[n.min(511 - n)])
            .collect();
        // far under what 24 bits hold and far over what an f64 rounds off
        let near = 1e-13 * coeffs.iter().map(|v| v.abs()).sum::<f64>().max(1.0);
        let mut x = [0.0; 512];
        imdct.windowed(&coeffs, short, &mut x);
        for (n, (a, b)) in x.iter().zip(&expected).enumerate() {
            assert!((a - b).abs() <= near, "{} {n}: {a} {b}", r[0]);
        }
        if r[0].ends_with("-0") {
            (delay, before) = ([0.0; 256], [0.0; 256]);
        }
        let mut out = [0.0; 256];
        imdct.process(&coeffs, short, &mut delay, &mut out);
        for n in 0..256 {
            let sum = 2.0 * (expected[n] + before[n]);
            assert!((out[n] - sum).abs() <= 1e-10, "{} sum {n}", r[0]);
        }
        before.copy_from_slice(&expected[256..]);
        seen[usize::from(short)] += 1;
    }
    assert!(seen[0] > 0 && seen[1] > 0, "{seen:?}");
}

/// What the reference says of one coefficient.
enum Cell {
    /// Nothing: it does not cover the bin.
    Open,
    /// A value, how far off it may be, and whether a draw of the dither is to
    /// be multiplied in: of the channel's own (`d`) or its coupled bins (`c`).
    Value(f64, f64, u8),
}

/// The cells of a channel, up to the last that is not nought.
fn cells(word: &str) -> Vec<Cell> {
    let mut cells = Vec::new();
    let mut rest = word;
    while let Some(&kind) = rest.as_bytes().first() {
        let long = match kind {
            b'.' => {
                cells.push(Cell::Value(0.0, 0.0, b'v'));
                1
            }
            b'?' => {
                cells.push(Cell::Open);
                1
            }
            _ => {
                let near = match rest.as_bytes()[1] {
                    b'~' => 0.0,
                    mark => 0.5f64.powi(i32::from(mark) - 33),
                };
                let bits = u32::from_str_radix(&rest[2..10], 16).unwrap();
                cells.push(Cell::Value(f64::from(f32::from_bits(bits)), near, kind));
                10
            }
        };
        rest = &rest[long..];
    }
    cells
}

/// The bytes of a frame, whose noughts at the end the file leaves out.
fn bytes(size: &str, digits: &str) -> Vec<u8> {
    let mut frame = vec![0; number(size)];
    for (i, c) in digits.chars().enumerate() {
        frame[i / 2] |= (c.to_digit(16).unwrap() as u8) << (4 * (1 - i % 2));
    }
    frame
}

#[test]
fn the_frames_decode_to_what_the_reference_makes_of_them() {
    let opts = Options {
        block_info: true,
        ..Options::default()
    };
    let (mut frame, mut name) = (None, "");
    let mut dither = Dither::new();
    let (mut blk, mut ch) = (0, 0);
    // frames, channels, coefficients, extensions
    let mut seen = [0; 4];
    for line in SELECTION.lines() {
        let r: Vec<&str> = line.split(' ').collect();
        match r[0] {
            "frame" => {
                name = r[1];
                let parsed = Frame::parse(&bytes(r[2], r[3]), &mut Noise::default(), opts);
                frame = Some(parsed.unwrap_or_else(|e| panic!("{name}: {e}")));
                // the bits the dither is seeded from are nought in these frames
                dither.seed_from_frame(0);
                blk = usize::MAX;
                seen[0] += 1;
            }
            "block" => {
                blk = blk.wrapping_add(1);
                ch = 0;
                let info = frame.as_ref().unwrap().blocks[blk].info.as_ref().unwrap();
                assert_eq!(info.end_bit, number::<usize>(r[1]), "{name} {blk}");
            }
            "channel" => {
                let block = &frame.as_ref().unwrap().blocks[blk];
                let info = block.info.as_ref().unwrap();
                let (exps, baps) = (exponents(r[1]), pointers(r[2]));
                assert_eq!(info.exps[ch][..exps.len()], exps, "{name} {blk} {ch}");
                assert_eq!(info.bap[ch][..baps.len()], baps, "{name} {blk} {ch}");
                let cells = cells(r[3]);
                for (k, &ours) in block.coeffs[ch].iter().enumerate() {
                    let (value, near) = match cells.get(k) {
                        None => (0.0, 0.0),
                        Some(Cell::Open) => continue,
                        Some(&Cell::Value(v, near, b'd')) => (v * dither.own(blk, ch), near),
                        Some(&Cell::Value(v, near, b'c')) => (v * dither.coupled(blk, ch), near),
                        Some(&Cell::Value(v, near, _)) => (v, near),
                    };
                    assert!(
                        (ours - value).abs() <= near,
                        "{name} {blk} {ch} {k}: {ours} {value} {near}"
                    );
                    seen[2] += 1;
                }
                ch += 1;
                seen[1] += 1;
            }
            "spx" => {
                let ch: usize = number(r[1]);
                let first: usize = number(r[2]);
                let (sizes, scale, value) = (list::<usize>(r[3]), reals(r[4]), reals(r[5]));
                // the notch reaches two bins below the extension, the noise does not
                let mut noise = vec![0.0; value.len()];
                dither.spx(blk, ch, &mut noise[2..]);
                let mut at = 2;
                for (size, scale) in sizes.iter().zip(&scale) {
                    noise[at..at + size].iter_mut().for_each(|v| *v *= scale);
                    at += size;
                }
                assert_eq!(at, value.len(), "{name}");
                let coeffs = &frame.as_ref().unwrap().blocks[blk].coeffs[ch];
                let near = 1e-12 * value.iter().map(|v| v.abs()).sum::<f64>().max(1.0);
                for (n, (v, noise)) in value.iter().zip(&noise).enumerate() {
                    let ours = coeffs[first + n];
                    assert!(
                        (ours - (v + noise)).abs() <= near,
                        "{name} {blk} {ch} {}: {ours} {v} {noise}",
                        first + n
                    );
                }
                seen[3] += 1;
            }
            _ => {}
        }
    }
    assert!(
        seen[0] > 20 && seen[1] > 50 && seen[2] > 10_000 && seen[3] > 4,
        "{seen:?}"
    );
}

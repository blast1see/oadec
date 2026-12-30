//! The decoder held to a reference that shares no code with it.
//!
//! `tools/eac3_reference/reference.py` was written from the text of ETSI TS
//! 102 366 V1.4.1 alone, without access to this crate, and `hybrid/aht.py`
//! beside it, for the adaptive hybrid transform, in the same way.
//! `selection.txt` has its tables and what it says about chosen cases;
//! `select_vectors.py` writes the file and describes it. `docs/eac3.md` has
//! what this covers and what it does not.
//!
//! The bounds are those written down before the two were first compared. A
//! test that fails here has found something: the bound is not what to change.

use crate::bitalloc::{self, AllocParams, DeltaBa};
use crate::dither::Dither;
use crate::frame::{Frame, Noise, Options};
use crate::imdct::Imdct;
use crate::{fixed, tables, vq};

const SELECTION: &str = include_str!("../../../tools/eac3_reference/selection.txt");
/// Annex E.3 as the author of the reference copied it: pointer, index and the
/// six words.
const VECTORS: &str = include_str!("../../../tools/eac3_reference/hybrid/vq.txt");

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
        .map(|c| c.to_digit(20).unwrap() as u8)
        .collect()
}

#[test]
fn the_tables_are_those_of_the_reference() {
    fn of<T: Copy + Into<i64>>(table: &[T]) -> Vec<i64> {
        table.iter().map(|&v| v.into()).collect()
    }
    fn remap(table: &[(i16, i16, i16)]) -> Vec<i64> {
        table
            .iter()
            .flat_map(|&(a, b, below)| [a, b, below].map(i64::from))
            .collect()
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
                assert!((w - e as f64 / 1e5).abs() <= 6e-6, "{name} {n}: {w} {e}");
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
            "HEBAPTAB" => of(&tables::HEBAPTAB),
            "HEBAP_BITS" => of(&tables::HEBAP_BITS),
            // a, b, and b of the codes below nought; for gain 1 both are nought
            "REMAP1" => tables::GAQ_REMAP_A_G1
                .iter()
                .flat_map(|&a| [i64::from(a), 0, 0])
                .collect(),
            "REMAP2" => remap(&tables::GAQ_REMAP_G2),
            "REMAP4" => remap(&tables::GAQ_REMAP_G4),
            _ => panic!("a table the test does not know: {name}"),
        };
        assert_eq!(ours, expected, "{name}");
    }
    assert_eq!(seen, 24);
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
fn the_vectors_of_the_hybrid_transform_are_those_of_the_reference() {
    let mut at = [0; 8];
    for line in VECTORS.lines() {
        let words: Vec<&str> = line.split(' ').collect();
        let pointer: usize = number(words[0]);
        assert_eq!(number::<usize>(words[1]), at[pointer], "{line}");
        let expected: Vec<i16> = words[2..]
            .iter()
            .map(|w| u16::from_str_radix(w, 16).unwrap() as i16)
            .collect();
        assert_eq!(
            vq::table(pointer as u8)[at[pointer]].to_vec(),
            expected,
            "{line}"
        );
        at[pointer] += 1;
    }
    for (pointer, &count) in at.iter().enumerate().skip(1) {
        assert_eq!(vq::table(pointer as u8).len(), count, "{pointer}");
    }
    assert_eq!(at.iter().sum::<usize>(), 956);
}

/// The allocations of one kind of record, with the pointers of the hybrid
/// transform or without; how many there were.
fn allocations(kind: &str, hybrid: bool) -> usize {
    let mut seen = 0;
    for r in records(kind) {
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
            hybrid,
            &mut bap,
        );
        assert_eq!(bap[from..end], expected[from - first..], "{}", r[0]);
        seen += 1;
    }
    seen
}

#[test]
fn the_allocation_is_that_of_the_reference() {
    assert_eq!(allocations("alloc", false), 116);
}

#[test]
fn the_allocation_of_the_hybrid_transform_is_that_of_the_reference() {
    assert_eq!(allocations("halloc", true), 10);
}

/// The transform across the six blocks on whole mantissas. A coefficient is
/// the first 15 bits, rounded down, of a sum whose cosines have 13 bits behind
/// the point, and the reference may lie as far from it as that takes it.
#[test]
fn the_transform_across_the_blocks_is_that_of_the_reference() {
    let mut seen = 0;
    for r in records("hybrid") {
        let exp: u8 = number(r[1]);
        let mantissas = list::<i32>(r[2]).into_iter().map(|v| [v]);
        let mantissas: Vec<[i32; 1]> = mantissas.collect();
        let expected = reals(r[3]);
        assert_eq!((mantissas.len(), expected.len()), (6, 6));
        // in units of 2^-15, before the exponent
        let unit = 2f64.powi(15 + i32::from(exp));
        let sum: f64 = mantissas.iter().map(|v| f64::from(v[0].abs()) + 1.25).sum();
        let near = sum / 16384.0 + 1e-12 * sum;
        for (blk, expected) in expected.iter().enumerate() {
            let mut out = [0.0];
            fixed::hybrid_block(&mantissas, 0..1, blk, &[exp], &mut out);
            let (ours, expected) = (out[0] * unit, expected * unit);
            let power = f64::from_bits(ours.abs().to_bits() & (0x7ff << 52));
            let apart = expected - ours;
            assert!(
                -near <= apart && apart <= near + power / 16384.0,
                "{} {blk}: {ours} {expected}",
                r[0]
            );
        }
        seen += 1;
    }
    assert_eq!(seen, 18);
}

#[test]
fn the_inverse_transform_is_that_of_the_reference() {
    let imdct = Imdct::new();
    let mut delay = [0.0; 256];
    // the second half of the block before, and the sum of its coefficients
    let (mut before, mut sum_before) = ([0.0; 256], 0.0);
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
        let sum = coeffs.iter().map(|v| v.abs()).sum::<f64>();
        let near = 1e-12 * sum.max(1.0);
        let mut x = [0.0; 512];
        imdct.windowed(&coeffs, short, &mut x);
        for (n, (a, b)) in x.iter().zip(&expected).enumerate() {
            assert!((a - b).abs() <= near, "{} {n}: {a} {b}", r[0]);
        }
        if r[0].ends_with("-0") {
            (delay, before, sum_before) = ([0.0; 256], [0.0; 256], 0.0);
        }
        let mut out = [0.0; 256];
        imdct.process(&coeffs, short, &mut delay, &mut out);
        // two blocks go into a sample
        let near = 1e-12 * (sum + sum_before).max(1.0);
        for n in 0..256 {
            let (a, b) = (out[n], 2.0 * (expected[n] + before[n]));
            assert!((a - b).abs() <= near, "{} pcm {n}: {a} {b}", r[0]);
        }
        before.copy_from_slice(&expected[256..]);
        sum_before = sum;
        seen[usize::from(short)] += 1;
    }
    assert_eq!(seen, [4, 6]);
}

/// What the reference says of one coefficient.
#[derive(Debug)]
enum Cell {
    /// Nothing: it does not cover the bin.
    Open,
    /// This value.
    Value(f64),
    /// From the first to the second.
    Range(f64, f64),
    /// This times the next draw of the channel's own dither.
    Own(f64),
    /// This times the next draw of its coupled dither, rounded down to 15 bits.
    Coupled(f64),
    /// As `Own` and `Coupled`, where the channel, or the coupling channel, has
    /// the hybrid transform.
    OwnHybrid(f64),
    CoupledHybrid(f64),
}

/// The cells of a channel, up to the last that is not nought.
fn cells(word: &str) -> Vec<Cell> {
    let mut cells = Vec::new();
    let mut rest = word;
    while let Some(kind) = rest.chars().next() {
        let long = match kind {
            '.' | '?' => 1,
            'r' => 33,
            _ => 9,
        };
        let (cell, after) = rest.split_at(long);
        rest = after;
        let single = || f64::from(f32::from_bits(u32::from_str_radix(&cell[1..], 16).unwrap()));
        cells.push(match kind {
            '.' => Cell::Value(0.0),
            '?' => Cell::Open,
            'v' => Cell::Value(single()),
            'd' => Cell::Own(single()),
            'c' => Cell::Coupled(single()),
            'h' => Cell::OwnHybrid(single()),
            'k' => Cell::CoupledHybrid(single()),
            'r' => {
                let ends = reals(&cell[1..]);
                Cell::Range(ends[0], ends[1])
            }
            _ => panic!("a cell the test does not know: {kind}"),
        });
    }
    cells
}

/// Whether `ours` is `factor` times `draw` with its size rounded down to 15
/// bits as a two's complement number is, which is before the phase flag that
/// a factor below nought has in it turns it.
fn is_rounded_down(ours: f64, factor: f64, draw: f64) -> bool {
    let exact = factor.abs() * draw;
    let ours = if factor < 0.0 { -ours } else { ours };
    // the power of two under it, and the last of 15 bits from there
    let power = f64::from_bits(exact.to_bits() & (0x7ff << 52));
    let last = power / 16384.0;
    if exact % last == 0.0 || exact == 0.0 {
        ours == exact
    } else {
        exact - last < ours && ours <= exact
    }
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
    // a frame has the blocks the file has, and a block the channels
    let whole = |frame: &Option<Frame>, blk: usize, ch: usize| {
        if let Some(frame) = frame {
            assert_eq!(
                (blk + 1, ch),
                (frame.blocks.len(), frame.blocks[blk].coeffs.len())
            );
        }
    };
    // the exponents and pointers each channel had last, for a block that says `=`
    let mut last: Vec<[Vec<u8>; 2]> = Vec::new();
    // frames, channels, coefficients, extensions
    let mut seen = [0; 4];
    for line in SELECTION.lines() {
        let r: Vec<&str> = line.split(' ').collect();
        match r[0] {
            "frame" => {
                whole(&frame, blk, ch);
                name = r[1];
                let parsed = Frame::parse(&bytes(r[2], r[3]), &mut Noise::default(), opts);
                frame = Some(parsed.unwrap_or_else(|e| panic!("{name}: {e}")));
                // the bits the dither is seeded from are nought in these frames
                dither.seed_from_frame(0);
                blk = usize::MAX;
                last.clear();
                seen[0] += 1;
            }
            "block" => {
                let blocks = &frame.as_ref().unwrap().blocks;
                if let Some(before) = blocks.get(blk) {
                    assert_eq!(ch, before.coeffs.len(), "{name} {blk}");
                }
                blk = blk.wrapping_add(1);
                ch = 0;
                let info = blocks[blk].info.as_ref().unwrap();
                assert_eq!(info.end_bit, number::<usize>(r[1]), "{name} {blk}");
            }
            "channel" => {
                let block = &frame.as_ref().unwrap().blocks[blk];
                let info = block.info.as_ref().unwrap();
                if last.len() == ch {
                    last.push([Vec::new(), Vec::new()]);
                }
                if r[1] != "=" {
                    last[ch][0] = exponents(r[1]);
                }
                if r[2] != "=" {
                    last[ch][1] = pointers(r[2]);
                }
                assert_eq!(info.exps[ch], last[ch][0], "{name} {blk} {ch}");
                assert_eq!(info.bap[ch], last[ch][1], "{name} {blk} {ch}");
                let cells = cells(r[3]);
                for (k, &ours) in block.coeffs[ch].iter().enumerate() {
                    let holds = match cells.get(k) {
                        None => ours == 0.0,
                        Some(Cell::Open) => continue,
                        Some(&Cell::Value(v)) => ours == v,
                        Some(&Cell::Range(low, high)) => low <= ours && ours <= high,
                        Some(&Cell::Own(v)) => ours == v * dither.own(blk, ch),
                        Some(&Cell::Coupled(v)) => {
                            is_rounded_down(ours, v, dither.coupled(blk, ch))
                        }
                        Some(&Cell::OwnHybrid(v)) => ours == v * dither.hybrid(blk, ch),
                        Some(&Cell::CoupledHybrid(v)) => {
                            is_rounded_down(ours, v, dither.coupled_hybrid(blk, ch))
                        }
                    };
                    assert!(
                        holds,
                        "{name} {blk} {ch} {k}: {ours} is not {:?}",
                        cells.get(k)
                    );
                    seen[2] += 1;
                }
                ch += 1;
                seen[1] += 1;
            }
            "spx" => {
                let ch: usize = number(r[1]);
                let first: usize = number(r[2]);
                let (sizes, input) = (list::<usize>(r[3]), reals(r[4])[0]);
                let (scale, value) = (reals(r[5]), reals(r[6]));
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
                let near = 1e-12 * input.max(1.0);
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
            "table" | "strategy" | "alloc" | "transform" | "halloc" | "hybrid" => {}
            kind => panic!("a record the test does not know: {kind}"),
        }
    }
    whole(&frame, blk, ch);
    assert_eq!(seen, [33, 214, 53_094, 11]);
}

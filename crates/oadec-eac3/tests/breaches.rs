//! A synthetic positive test for every constraint the parser records as a
//! [`Breach`]: a frame written bit by bit that breaks it, and beside it the
//! frame written without the breach, which records nothing.
//!
//! The frames are 2/0 (one is 1/0), with no LFE, and every SNR offset is
//! nought, so that no mantissa has a bit: what the blocks say of exponents,
//! bit allocation and coupling then costs only the fields that say it, and
//! a frame can be laid out by counting them.

use oadec_bits::BitWriter;
use oadec_eac3::{Breach, BreachKind, Frame, Noise, Options};

const D15: u32 = 1;
const REUSE: u32 = 0;
/// Three exponent differences of nought in one group (clause 7.1.3).
const FLAT: u32 = 62;

/// What a frame records, whether all of it parses or not.
fn breaches(frame: &[u8]) -> Vec<Breach> {
    match Frame::parse_partial(frame, &mut Noise::default(), Options::default()) {
        Ok(f) => f.breaches,
        Err(p) => p.breaches,
    }
}

/// The kind, the block and the element of each breach.
fn said(frame: &[u8]) -> Vec<(BreachKind, Option<u8>, &'static str, Option<u8>)> {
    breaches(frame)
        .iter()
        .map(|b| (b.kind, b.block, b.element, b.channel))
        .collect()
}

/// That a frame parses in full and records nothing.
fn clean(frame: &[u8]) {
    let parsed = Frame::parse(frame, &mut Noise::default(), Options::default())
        .expect("the frame without the breach parses");
    assert!(
        parsed.breaches.is_empty(),
        "the frame without the breach records {:?}",
        parsed.breaches
    );
}

// ---------------------------------------------------------------------------
// AC-3

/// Coupling as one block of an AC-3 frame states it.
#[derive(Clone)]
struct Coupling {
    chincpl: Vec<bool>,
    cplbegf: u32,
    cplendf: u32,
    /// `cplcoe` of each channel in coupling.
    cplcoe: Vec<bool>,
    /// New coupling exponents (D15), or a reuse.
    new_exponents: bool,
    cplleake: bool,
}

impl Coupling {
    fn both() -> Self {
        Self {
            chincpl: vec![true, true],
            cplbegf: 0,
            cplendf: 0,
            cplcoe: vec![true, true],
            new_exponents: true,
            cplleake: true,
        }
    }

    fn subbands(&self) -> u32 {
        3 + self.cplendf - self.cplbegf
    }

    fn start(&self) -> usize {
        37 + 12 * self.cplbegf as usize
    }

    fn end(&self) -> usize {
        37 + 12 * (self.cplendf as usize + 3)
    }
}

/// What a block says of the delta bit allocation of one channel: `deltbae`
/// and, for a code of 1, the segments as (offset, length).
type Delta = (u32, Vec<(u32, u32)>);

/// One AC-3 block. The default is a block that keeps what the block before
/// it said.
#[derive(Clone, Default)]
struct Ac3Block {
    /// `None`: `cplstre` 0. `Some(None)`: coupling not in use.
    coupling: Option<Option<Coupling>>,
    /// `rematstr` and the flags, all 0.
    rematstr: bool,
    /// New exponents (D15) for each channel, or a reuse.
    new_exponents: Vec<bool>,
    baie: bool,
    snroffste: bool,
    /// `deltbaie` and, per channel, the code and the segments (offset,
    /// length) sent for a code of 1.
    delta: Option<Vec<Delta>>,
    /// Bytes of skip field.
    skip: Option<usize>,
}

impl Ac3Block {
    /// What block 0 of a frame has to say, without coupling.
    fn first(channels: usize) -> Self {
        Self {
            coupling: Some(None),
            rematstr: true,
            new_exponents: vec![true; channels],
            baie: true,
            snroffste: true,
            ..Self::default()
        }
    }

    fn keeping(channels: usize) -> Self {
        Self {
            new_exponents: vec![false; channels],
            ..Self::default()
        }
    }
}

struct Ac3 {
    acmod: u32,
    /// `frmsizecod` at 48 kHz.
    frmsizecod: u32,
    dialnorm: u32,
    blocks: Vec<Ac3Block>,
    /// Give block 4 the skip field that puts the mantissas of block 5 at
    /// the first five eighths of the frame, as clause 4.5 asks of them,
    /// where block 4 has none of its own.
    pad: bool,
    /// A block whose channel bandwidth codes are 61, which the syntax does
    /// not have: the parse fails there.
    broken: Option<usize>,
    /// The auxiliary data the frame declares: `auxdatae` set, and
    /// `auxdatal` this many bits of zeros before it.
    aux: Option<usize>,
}

impl Ac3 {
    /// A 2/0 frame of 32 kbit/s that breaks nothing: block 0 says all of it
    /// and the other blocks keep it.
    fn stereo() -> Self {
        let mut blocks = vec![Ac3Block::first(2)];
        blocks.extend((1..6).map(|_| Ac3Block::keeping(2)));
        Self {
            acmod: 2,
            frmsizecod: 0,
            dialnorm: 27,
            blocks,
            pad: true,
            broken: None,
            aux: None,
        }
    }

    /// [`Ac3::stereo`] at 128 kbit/s, which has the room for a block 1
    /// that says as much as block 0.
    fn roomy() -> Self {
        Self {
            frmsizecod: 16,
            ..Self::stereo()
        }
    }

    fn channels(&self) -> usize {
        if self.acmod == 2 { 2 } else { 1 }
    }

    fn words(&self) -> usize {
        // 32, 40, 48 ... kbit/s at 48 kHz: two words to the kbit/s
        const KBPS: [usize; 19] = [
            32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320, 384, 448, 512, 576, 640,
        ];
        KBPS[self.frmsizecod as usize / 2] * 2
    }

    fn bytes(&self) -> Vec<u8> {
        let (out, block5) = self.write(None);
        if !self.pad || self.blocks[4].skip.is_some() {
            return out;
        }
        let words = self.words();
        let five_eighths = ((words >> 1) + (words >> 3)) * 16;
        let bytes = five_eighths.saturating_sub(block5 + 9).div_ceil(8);
        self.write(Some(bytes)).0
    }

    /// The frame, with `skip` bytes of skip field in block 4, and the bit
    /// where the mantissas of block 5 begin.
    fn write(&self, skip: Option<usize>) -> (Vec<u8>, usize) {
        let nf = self.channels();
        let mut w = BitWriter::new();
        // syncinfo: crc1 is not checked by the parser
        w.write(0x0B77, 16);
        w.write(0, 16);
        w.write(0, 2);
        w.write(self.frmsizecod, 6);
        // bsi: bsid 8, bsmod 0
        w.write(8, 5);
        w.write(0, 3);
        w.write(self.acmod, 3);
        if self.acmod == 2 {
            w.write(0, 2); // dsurmod
        }
        w.write(0, 1); // lfeon
        w.write(self.dialnorm, 5);
        w.write(0, 3); // compre, langcode, audprodie
        w.write(0, 2); // copyrightb, origbs
        w.write(0, 3); // timecod1e, timecod2e, addbsie
        let mut block5 = 0;
        let mut coupling: Option<Coupling> = None;
        for (blk, b) in self.blocks.iter().enumerate() {
            // a block that keeps the coupling strategy keeps the rest too
            let fresh = b.coupling.is_some();
            w.write(0, nf as u32); // blksw
            w.write(0, nf as u32); // dithflag
            w.write(0, 1); // dynrnge
            w.write_bit(b.coupling.is_some());
            if let Some(state) = &b.coupling {
                w.write_bit(state.is_some());
                if let Some(c) = state {
                    for &inc in &c.chincpl {
                        w.write_bit(inc);
                    }
                    if self.acmod == 2 {
                        w.write(0, 1); // phsflginu
                    }
                    w.write(c.cplbegf, 4);
                    w.write(c.cplendf, 4);
                    w.write(0, c.subbands() - 1); // cplbndstrc
                }
                coupling = state.clone();
            }
            if let Some(c) = &coupling {
                let mut coe = c.cplcoe.iter();
                for _ in c.chincpl.iter().filter(|&&inc| inc) {
                    let new = *coe.next().expect("a cplcoe for every coupled channel") && fresh;
                    w.write_bit(new);
                    if new {
                        w.write(0, 2); // mstrcplco
                        for _ in 0..c.subbands() {
                            w.write(0, 8); // cplcoexp, cplcomant
                        }
                    }
                }
            }
            if self.acmod == 2 {
                w.write_bit(b.rematstr);
                if b.rematstr {
                    let bands = match &coupling {
                        Some(c) if c.cplbegf == 0 => 2,
                        Some(c) if c.cplbegf < 3 => 3,
                        _ => 4,
                    };
                    w.write(0, bands);
                }
            }
            let cpl_exponents = fresh && coupling.as_ref().is_some_and(|c| c.new_exponents);
            if coupling.is_some() {
                w.write(if cpl_exponents { D15 } else { REUSE }, 2);
            }
            for &new in &b.new_exponents {
                w.write(if new { D15 } else { REUSE }, 2);
            }
            let coupled = |ch: usize| coupling.as_ref().is_some_and(|c| c.chincpl[ch]);
            for (ch, &new) in b.new_exponents.iter().enumerate() {
                if new && !coupled(ch) {
                    // chbwcod: 73 bins
                    w.write(if self.broken == Some(blk) { 61 } else { 0 }, 6);
                }
            }
            if let Some(c) = coupling.as_ref().filter(|_| cpl_exponents) {
                w.write(7, 4);
                for _ in 0..(c.end() - c.start()) / 3 {
                    w.write(FLAT, 7);
                }
            }
            for (ch, &new) in b.new_exponents.iter().enumerate() {
                if new {
                    let end = coupling
                        .as_ref()
                        .filter(|c| c.chincpl[ch])
                        .map_or(73, Coupling::start);
                    w.write(12, 4);
                    for _ in 0..(end - 1) / 3 {
                        w.write(FLAT, 7);
                    }
                    w.write(0, 2); // gainrng
                }
            }
            w.write_bit(b.baie);
            if b.baie {
                w.write(0b10_01_01_10, 8); // sdcycod, fdcycod, sgaincod, dbpbcod
                w.write(7, 3); // floorcod
            }
            w.write_bit(b.snroffste);
            if b.snroffste {
                w.write(0, 6); // csnroffst
                let slots = nf + usize::from(coupling.is_some());
                w.write(0, 7 * slots as u32); // fsnroffst, fgaincod
            }
            if let Some(c) = &coupling {
                let cplleake = c.cplleake && fresh;
                w.write_bit(cplleake);
                if cplleake {
                    w.write(0, 6);
                }
            }
            w.write_bit(b.delta.is_some());
            if let Some(delta) = &b.delta {
                if coupling.is_some() {
                    w.write(2, 2);
                }
                for (code, _) in delta {
                    w.write(*code, 2);
                }
                for (code, segments) in delta {
                    if *code == 1 {
                        w.write(segments.len() as u32 - 1, 3);
                        for &(offset, length) in segments {
                            w.write(offset, 5);
                            w.write(length, 4);
                            w.write(4, 3); // deltba: +6 dB
                        }
                    }
                }
            }
            let skip = if blk == 4 { b.skip.or(skip) } else { b.skip };
            w.write_bit(skip.is_some());
            if let Some(bytes) = skip {
                w.write(bytes as u32, 9);
                w.write_zeros(8 * bytes);
            }
            if blk == 5 {
                block5 = w.position();
            }
        }
        let mut out = w.finish();
        out.resize(self.words() * 2, 0);
        if let Some(len) = self.aux {
            let bits = out.len() * 8;
            let mut set = |i: usize| out[i >> 3] |= 0x80 >> (i & 7);
            set(bits - 18); // auxdatae
            for i in 0..14 {
                if len >> (13 - i) & 1 == 1 {
                    set(bits - 32 + i); // auxdatal
                }
            }
        }
        (out, block5)
    }
}

#[test]
fn the_ac3_frames_without_a_breach_record_nothing() {
    clean(&Ac3::stereo().bytes());
    let mut coupled = Ac3::stereo();
    coupled.blocks[0].coupling = Some(Some(Coupling::both()));
    clean(&coupled.bytes());
}

/// What a frame broke before its parse failed is kept in what the failure
/// leaves.
#[test]
fn a_breach_before_a_failure_is_kept() {
    let mut f = Ac3::stereo();
    f.blocks[0].new_exponents[1] = false;
    f.blocks[1].new_exponents = vec![true, true];
    f.broken = Some(1);
    let failed = Frame::parse_partial(&f.bytes(), &mut Noise::default(), Options::default())
        .expect_err("a bandwidth code of 61 does not parse");
    assert_eq!(failed.blocks.len(), 1);
    assert_eq!(
        failed
            .breaches
            .iter()
            .map(|b| (b.kind, b.block))
            .collect::<Vec<_>>(),
        [(BreachKind::ExponentReuse, Some(0))]
    );
}

#[test]
fn a_dialnorm_of_nought_is_reserved() {
    let mut f = Ac3::stereo();
    f.dialnorm = 0;
    assert_eq!(
        said(&f.bytes()),
        [(BreachKind::DialnormReserved, None, "dialnorm", None)]
    );
}

#[test]
fn block_0_reuses_nothing() {
    let mut f = Ac3::stereo();
    f.blocks[0].new_exponents[1] = false;
    assert_eq!(
        said(&f.bytes()),
        [(BreachKind::ExponentReuse, Some(0), "chexpstr", Some(1))]
    );
    let reuse = |edit: fn(&mut Ac3Block), element: &'static str| {
        let mut f = Ac3::stereo();
        edit(&mut f.blocks[0]);
        assert_eq!(
            said(&f.bytes()),
            [(BreachKind::ParameterReuse, Some(0), element, None)],
            "{element}"
        );
    };
    reuse(|b| b.coupling = None, "cplstre");
    reuse(|b| b.rematstr = false, "rematstr");
    reuse(|b| b.baie = false, "baie");
    reuse(|b| b.snroffste = false, "snroffste");
    let mut f = Ac3::stereo();
    f.blocks[0].delta = Some(vec![(0, vec![]), (2, vec![])]);
    assert_eq!(
        said(&f.bytes()),
        [(BreachKind::ParameterReuse, Some(0), "deltbae", Some(0))]
    );
}

/// Coupling that begins in block 1 sends all of its information there
/// (clause 4.5, item 4).
#[test]
fn coupling_begins_with_all_it_needs() {
    let begun = |edit: fn(&mut Coupling)| {
        let mut f = Ac3::roomy();
        let mut c = Coupling::both();
        edit(&mut c);
        f.blocks[1].coupling = Some(Some(c));
        f.blocks[1].new_exponents = vec![true, true];
        f.blocks[1].rematstr = true;
        f.bytes()
    };
    clean(&begun(|_| {}));
    assert_eq!(
        said(&begun(|c| c.cplcoe[1] = false)),
        [(BreachKind::ParameterReuse, Some(1), "cplcoe", Some(1))]
    );
    assert_eq!(
        said(&begun(|c| c.new_exponents = false)),
        [(BreachKind::ExponentReuse, Some(1), "cplexpstr", None)]
    );
    assert_eq!(
        said(&begun(|c| c.cplleake = false)),
        [(BreachKind::ParameterReuse, Some(1), "cplleake", None)]
    );
}

#[test]
fn coupling_has_two_channels_in_it() {
    let mut f = Ac3::stereo();
    let mut c = Coupling::both();
    c.chincpl = vec![true, false];
    c.cplcoe = vec![true];
    f.blocks[0].coupling = Some(Some(c.clone()));
    let got = said(&f.bytes());
    assert_eq!(
        got[0],
        (
            BreachKind::CouplingChannels,
            Some(0),
            "with fewer than two channels in it",
            None
        )
    );
    let mut mono = Ac3 {
        acmod: 1,
        ..Ac3::stereo()
    };
    mono.blocks = vec![Ac3Block::first(1)];
    mono.blocks.extend((1..6).map(|_| Ac3Block::keeping(1)));
    c.chincpl = vec![true];
    mono.blocks[0].coupling = Some(Some(c));
    assert_eq!(
        said(&mono.bytes())[0],
        (
            BreachKind::CouplingChannels,
            Some(0),
            "in a 1/0 or 1+1 frame",
            None
        )
    );
}

/// Clause 4.5, item 6: what is reused keeps its size.
#[test]
fn nothing_is_reused_after_its_size_changed() {
    // coupling begins in block 1 at bin 37, where the exponents of both
    // channels ended at bin 73, and the rematrixing bands go from four to two
    let mut f = Ac3::stereo();
    f.blocks[1].coupling = Some(Some(Coupling::both()));
    let got = said(&f.bytes());
    assert!(
        got.contains(&(BreachKind::ReuseAfterChange, Some(1), "rematflg", None)),
        "{got:?}"
    );
    for ch in 0..2 {
        assert!(
            got.contains(&(BreachKind::ReuseAfterChange, Some(1), "exponents", Some(ch))),
            "{got:?}"
        );
    }
    // the coupling range moves in block 1 and its exponents are reused
    let mut f = Ac3::stereo();
    f.blocks[0].coupling = Some(Some(Coupling::both()));
    let mut moved = Coupling::both();
    moved.cplendf = 1;
    moved.new_exponents = false;
    moved.cplcoe = vec![true, true];
    f.blocks[1].coupling = Some(Some(moved));
    assert!(
        said(&f.bytes()).contains(&(
            BreachKind::ReuseAfterChange,
            Some(1),
            "coupling exponents",
            None
        )),
        "{:?}",
        said(&f.bytes())
    );
}

#[test]
fn a_delta_bit_allocation_code_of_3_is_reserved() {
    let mut f = Ac3::stereo();
    f.blocks[0].delta = Some(vec![(2, vec![]), (2, vec![])]);
    clean(&f.bytes());
    f.blocks[2].delta = Some(vec![(3, vec![]), (2, vec![])]);
    assert_eq!(
        said(&f.bytes()),
        [(BreachKind::DeltaReserved, Some(2), "deltbae", Some(0))]
    );
}

#[test]
fn delta_segments_stay_within_the_fifty_bands() {
    let within = |segments: Vec<(u32, u32)>| {
        let mut f = Ac3::stereo();
        f.blocks[0].delta = Some(vec![(1, segments), (2, vec![])]);
        f.bytes()
    };
    // bands 0 to 49: an offset of 31 and 15 bands, then 4 more
    clean(&within(vec![(31, 15), (0, 4)]));
    assert_eq!(
        said(&within(vec![(31, 15), (0, 5)])),
        [(
            BreachKind::DeltaRange,
            Some(0),
            "delta bit allocation",
            Some(0)
        )]
    );
}

/// Clause 4.5, items 1 and 2. Item 2 is broken where it is broken read
/// both ways: with every bit after block 5 the auxiliary data, and with the
/// data `auxdatal` declares.
#[test]
fn the_first_five_eighths_hold_blocks_0_and_1_and_block_5_follows_them() {
    // block 5 at the start of the frame and nothing declared: the first
    // reading is broken and the second is not
    let mut f = Ac3::stereo();
    f.pad = false;
    clean(&f.bytes());
    // 32 kbit/s: 1024 bits, of which three eighths are 384. Block 5 has no
    // mantissas, so what takes them is the declared data, auxdatal (14
    // bits), auxdatae and the error check (18): 352 bits of data fill them.
    f.aux = Some(352);
    clean(&f.bytes());
    f.aux = Some(353);
    let got = said(&f.bytes());
    assert_eq!(got.len(), 1, "{got:?}");
    assert_eq!(
        got[0].2,
        "the mantissas of block 5, the auxiliary data and the error check take more than the last three eighths of the frame"
    );
    // declared data that reaches back into the blocks (`auxdata_overrun`'s)
    // counts as far as the blocks end: with block 5 at five eighths, 352
    // bits of it fill the rest
    f.pad = true;
    clean(&f.bytes());
    let mut f = Ac3::stereo();
    f.blocks[1].new_exponents = vec![true, true];
    let got = said(&f.bytes());
    assert_eq!(got.len(), 1, "{got:?}");
    assert_eq!(
        got[0].2,
        "blocks 0 and 1 end past the first five eighths of the frame"
    );
}

// ---------------------------------------------------------------------------
// E-AC-3

/// A 2/0 E-AC-3 frame of six blocks, independent substream 0, with block 0
/// sending exponents (D15) that the others keep.
#[derive(Clone, Default)]
struct Eac3 {
    ahte: bool,
    transproce: bool,
    spxattene: bool,
    /// Channel 0 is in transient pre-noise processing and attenuated, where
    /// the frame says it has either.
    channel_0_uses: bool,
    frmfgaincode: bool,
    /// Blocks that set `fgaincode` (with codes of 4).
    fgaincode: Vec<usize>,
    /// Block 0: `spxinu` with `spxstrtf`, `spxbegf`, `spxendf`.
    spx: Option<(u32, u32, u32)>,
}

impl Eac3 {
    fn bytes(&self) -> Vec<u8> {
        const NF: usize = 2;
        let words = 200usize;
        let mut w = BitWriter::new();
        w.write(0x0B77, 16);
        w.write(0, 2); // strmtyp: independent
        w.write(0, 3); // substreamid
        w.write(words as u32 - 1, 11);
        w.write(0, 2); // fscod: 48 kHz
        w.write(3, 2); // numblkscod: six blocks
        w.write(2, 3); // acmod
        w.write(0, 1); // lfeon
        w.write(16, 5); // bsid
        w.write(27, 5); // dialnorm
        w.write(0, 1); // compre
        w.write(0, 3); // mixmdate, infomdate, addbsie
        // audfrm
        w.write(1, 1); // expstre
        w.write_bit(self.ahte);
        w.write(0, 2); // snroffststr
        w.write_bit(self.transproce);
        w.write(0, 3); // blkswe, dithflage, bamode
        w.write_bit(self.frmfgaincode);
        w.write(0, 2); // dbaflde, skipflde
        w.write_bit(self.spxattene);
        w.write(0, 1); // cplinu of block 0
        w.write(0, 5); // cplstre of blocks 1 to 5
        for blk in 0..6 {
            for _ in 0..NF {
                w.write(if blk == 0 { D15 } else { REUSE }, 2);
            }
        }
        w.write(0, 5 * NF as u32); // convexpstr
        if self.ahte {
            w.write(0, NF as u32); // chahtinu: one exponent set, no AHT
        }
        w.write(0, 10); // frmcsnroffst, frmfsnroffst
        if self.transproce {
            if self.channel_0_uses {
                w.write(1, 1); // chintransproc
                w.write(0, 18); // transprocloc, transproclen
                w.write(0, NF as u32 - 1);
            } else {
                w.write(0, NF as u32);
            }
        }
        if self.spxattene {
            if self.channel_0_uses {
                w.write(1, 1); // chinspxatten
                w.write(3, 5); // spxattencod
                w.write(0, NF as u32 - 1);
            } else {
                w.write(0, NF as u32);
            }
        }
        w.write(0, 1); // blkstrtinfoe
        for blk in 0..6 {
            w.write(0, 1); // dynrnge
            if blk > 0 {
                w.write(0, 1); // spxstre
            } else if let Some((strtf, begf, endf)) = self.spx {
                w.write(1, 1); // spxinu
                w.write(0b11, 2); // chinspx
                w.write(strtf, 2);
                w.write(begf, 3);
                w.write(endf, 3);
                // the rest of the block is not written: the breach is
                // recorded where the codes are read
                break;
            } else {
                w.write(0, 1); // spxinu
            }
            if blk == 0 {
                w.write(0, 4); // rematflg
            } else {
                w.write(0, 1); // rematstr
            }
            if blk == 0 {
                for _ in 0..NF {
                    w.write(0, 6); // chbwcod
                }
                for _ in 0..NF {
                    w.write(12, 4);
                    for _ in 0..24 {
                        w.write(FLAT, 7);
                    }
                    w.write(0, 2); // gainrng
                }
            }
            if self.frmfgaincode {
                let sent = self.fgaincode.contains(&blk);
                w.write_bit(sent);
                if sent {
                    w.write(0b100_100, 6);
                }
            }
            w.write(0, 1); // convsnroffste
        }
        let mut out = w.finish();
        out.resize(words * 2, 0);
        out
    }
}

#[test]
fn the_eac3_frame_without_a_breach_records_nothing() {
    clean(&Eac3::default().bytes());
    clean(
        &Eac3 {
            transproce: true,
            spxattene: true,
            channel_0_uses: true,
            ..Eac3::default()
        }
        .bytes(),
    );
    clean(
        &Eac3 {
            frmfgaincode: true,
            fgaincode: vec![3],
            ..Eac3::default()
        }
        .bytes(),
    );
}

#[test]
fn a_frame_flag_is_set_for_a_tool_the_frame_uses() {
    let unused = |f: Eac3, element: &'static str| {
        assert_eq!(
            said(&f.bytes()),
            [(BreachKind::UnusedFrameFlag, None, element, None)],
            "{element}"
        );
    };
    unused(
        Eac3 {
            ahte: true,
            ..Eac3::default()
        },
        "ahte",
    );
    unused(
        Eac3 {
            transproce: true,
            ..Eac3::default()
        },
        "transproce",
    );
    unused(
        Eac3 {
            spxattene: true,
            ..Eac3::default()
        },
        "spxattene",
    );
    unused(
        Eac3 {
            frmfgaincode: true,
            ..Eac3::default()
        },
        "frmfgaincode",
    );
}

#[test]
fn spectral_extension_has_a_region_to_copy_from_and_one_to_fill() {
    let spx = |codes| {
        said(
            &Eac3 {
                spx: Some(codes),
                ..Eac3::default()
            }
            .bytes(),
        )
    };
    // copy from bin band 0 into bands 2 to 5: nothing to say
    assert!(!spx((0, 0, 0)).iter().any(|b| b.0 == BreachKind::SpxRegion));
    // the copy starts at band 3, above the extension's begin at band 2
    assert_eq!(
        spx((3, 0, 0))[0],
        (
            BreachKind::SpxRegion,
            Some(0),
            "has no region to copy from",
            None
        )
    );
    // the copy starts at band 2, where the extension begins
    assert_eq!(
        spx((2, 0, 0))[0],
        (
            BreachKind::SpxRegion,
            Some(0),
            "has no region to copy from",
            None
        )
    );
    // the extension begins and ends at band 5
    assert_eq!(
        spx((0, 3, 0))[0],
        (
            BreachKind::SpxRegion,
            Some(0),
            "has no region to fill",
            None
        )
    );
    // the extension begins at band 7 and ends at band 5
    assert_eq!(
        spx((0, 5, 0))[0],
        (
            BreachKind::SpxRegion,
            Some(0),
            "has no region to fill",
            None
        )
    );
}

//! A writer of small MP4 files, with everything in them the reader has to
//! cope with, sound and otherwise.
#![allow(dead_code)]

/// A box.
pub fn bx(kind: &[u8; 4], data: &[u8]) -> Vec<u8> {
    sized(kind, 8 + data.len() as u32, data)
}

/// A box that says it is `size` bytes, whatever it holds.
pub fn sized(kind: &[u8; 4], size: u32, data: &[u8]) -> Vec<u8> {
    [&size.to_be_bytes()[..], kind, data].concat()
}

/// A box with a size of 64 bits.
pub fn large(kind: &[u8; 4], size: u64, data: &[u8]) -> Vec<u8> {
    sized(kind, 1, &[&size.to_be_bytes()[..], data].concat())
}

pub fn full(kind: &[u8; 4], version: u8, flags: u32, data: &[u8]) -> Vec<u8> {
    let head = u32::from(version) << 24 | flags;
    bx(kind, &[&head.to_be_bytes()[..], data].concat())
}

pub fn words(words: &[u32]) -> Vec<u8> {
    words.iter().flat_map(|w| w.to_be_bytes()).collect()
}

/// A box that is a table: its number of entries, and them.
pub fn table(kind: &[u8; 4], count: usize, entries: &[u32]) -> Vec<u8> {
    full(
        kind,
        0,
        0,
        &[words(&[count as u32]), words(entries)].concat(),
    )
}

pub fn ftyp() -> Vec<u8> {
    bx(b"ftyp", b"isom\0\0\x02\0isommp42")
}

pub fn mvhd(timescale: u32) -> Vec<u8> {
    full(
        b"mvhd",
        0,
        0,
        &[words(&[0, 0, timescale, 0]), vec![0; 80]].concat(),
    )
}

/// The data of an audio sample entry of `version`, with `boxes` behind it.
pub fn sound(version: u16, reference: u16, boxes: &[u8]) -> Vec<u8> {
    let more = [0, 16, 36][usize::from(version)];
    [
        &[0; 6][..],
        &reference.to_be_bytes(),
        &version.to_be_bytes(),
        &[0; 6],
        &[0, 2, 0, 16, 0, 0, 0, 0, 0xbb, 0x80, 0, 0],
        &vec![1; more],
        boxes,
    ]
    .concat()
}

pub fn stsd(entries: &[Vec<u8>]) -> Vec<u8> {
    let count = words(&[entries.len() as u32]);
    full(b"stsd", 0, 0, &[count, entries.concat()].concat())
}

/// A `trak`, box by box. Each can be put wrong by itself.
#[derive(Debug, Clone)]
pub struct Trak {
    pub tkhd: Vec<u8>,
    pub edts: Vec<u8>,
    pub mdhd: Vec<u8>,
    pub hdlr: Vec<u8>,
    pub dinf: Vec<u8>,
    pub stsd: Vec<u8>,
    pub stts: Vec<u8>,
    pub stsc: Vec<u8>,
    pub sizes: Vec<u8>,
    /// Where the chunks are, counted from the first byte of the media data;
    /// in the file as `co64` where `long`.
    pub offsets: Vec<u64>,
    pub long: bool,
    /// More boxes for the end of `stbl`, of `mdia` and of `trak`.
    pub in_stbl: Vec<u8>,
    pub in_mdia: Vec<u8>,
    pub in_trak: Vec<u8>,
}

pub fn tkhd(id: u32) -> Vec<u8> {
    full(
        b"tkhd",
        0,
        7,
        &[words(&[0, 0, id, 0, 0]), vec![0; 60]].concat(),
    )
}

pub fn mdhd(timescale: u32) -> Vec<u8> {
    // `eng`
    full(b"mdhd", 0, 0, &words(&[0, 0, timescale, 0, 0x15c7_0000]))
}

pub fn hdlr(kind: &[u8; 4], name: &[u8]) -> Vec<u8> {
    let head = [&[0; 4][..], kind, &[0; 12]].concat();
    full(b"hdlr", 0, 0, &[&head, name].concat())
}

/// `dinf` with one reference of `flags`.
pub fn dinf(flags: u32) -> Vec<u8> {
    let url = full(b"url ", 0, flags, &[]);
    bx(b"dinf", &full(b"dref", 0, 0, &[words(&[1]), url].concat()))
}

pub fn stsz(sizes: &[u32]) -> Vec<u8> {
    let head = words(&[0, sizes.len() as u32]);
    full(b"stsz", 0, 0, &[head, words(sizes)].concat())
}

impl Trak {
    /// A track of `codec` whose samples, of these sizes, are `each` to a
    /// chunk, one behind another from the first byte of the media data on.
    pub fn new(id: u32, codec: &[u8; 4], sizes: &[u32], each: usize) -> Self {
        let handler = match codec {
            b"avc1" => b"vide",
            _ => b"soun",
        };
        let mut offsets = Vec::new();
        let mut at = 0;
        for chunk in sizes.chunks(each) {
            offsets.push(at);
            at += chunk.iter().map(|&size| u64::from(size)).sum::<u64>();
        }
        let mut runs = Vec::new();
        if !sizes.is_empty() {
            runs.extend([1, each.min(sizes.len()) as u32, 1]);
            let rest = sizes.len() % each;
            if rest > 0 && offsets.len() > 1 {
                runs.extend([offsets.len() as u32, rest as u32, 1]);
            }
        }
        let times = match sizes.len() {
            0 => vec![],
            count => vec![count as u32, 40],
        };
        Self {
            tkhd: tkhd(id),
            edts: vec![],
            mdhd: mdhd(48_000),
            hdlr: hdlr(handler, b"Sound\0"),
            dinf: dinf(1),
            stsd: stsd(&[bx(codec, &sound(0, 1, &bx(b"dcfg", &[0; 3])))]),
            stts: table(b"stts", times.len() / 2, &times),
            stsc: table(b"stsc", runs.len() / 3, &runs),
            sizes: stsz(sizes),
            offsets,
            long: false,
            in_stbl: vec![],
            in_mdia: vec![],
            in_trak: vec![],
        }
    }

    /// The box, of a file whose media data begin at `base`.
    pub fn build(&self, base: u64) -> Vec<u8> {
        let count = words(&[self.offsets.len() as u32]);
        let places = self.offsets.iter().map(|at| at.wrapping_add(base));
        let offsets = if self.long {
            let places: Vec<u8> = places.flat_map(u64::to_be_bytes).collect();
            full(b"co64", 0, 0, &[count, places].concat())
        } else {
            let places: Vec<u8> = places.flat_map(|at| (at as u32).to_be_bytes()).collect();
            full(b"stco", 0, 0, &[count, places].concat())
        };
        let stbl = [
            &self.stsd[..],
            &self.stts,
            &self.stsc,
            &self.sizes,
            &offsets,
            &self.in_stbl,
        ];
        let minf = [
            full(b"smhd", 0, 0, &[0; 4]),
            self.dinf.clone(),
            bx(b"stbl", &stbl.concat()),
        ];
        let mdia = [
            &self.mdhd[..],
            &self.hdlr,
            &bx(b"minf", &minf.concat()),
            &self.in_mdia,
        ];
        let trak = [
            &self.tkhd[..],
            &self.edts,
            &bx(b"mdia", &mdia.concat()),
            &self.in_trak,
        ];
        bx(b"trak", &trak.concat())
    }
}

/// `moov` of these tracks, with `more` at its end.
pub fn moov(traks: &[Trak], more: &[u8], base: u64) -> Vec<u8> {
    let traks: Vec<u8> = traks.iter().flat_map(|trak| trak.build(base)).collect();
    bx(b"moov", &[&mvhd(1000)[..], &traks, more].concat())
}

/// A file with its `moov` before its media data.
pub fn first(traks: &[Trak], more: &[u8], media: &[u8]) -> Vec<u8> {
    let long = ftyp().len() + moov(traks, more, 0).len() + 8;
    let moov = moov(traks, more, long as u64);
    [ftyp(), moov, bx(b"mdat", media)].concat()
}

/// A file with its `moov` behind its media data.
pub fn last(traks: &[Trak], more: &[u8], media: &[u8]) -> Vec<u8> {
    let base = ftyp().len() as u64 + 8;
    [ftyp(), bx(b"mdat", media), moov(traks, more, base)].concat()
}

/// `mvex` with a `trex` of each `[track, entry, duration, size]`.
pub fn mvex(defaults: &[[u32; 4]]) -> Vec<u8> {
    let trex = defaults.iter().flat_map(|&[track, entry, duration, size]| {
        full(b"trex", 0, 0, &words(&[track, entry, duration, size, 0]))
    });
    bx(b"mvex", &trex.collect::<Vec<u8>>())
}

pub const DURATION: u32 = 0x100;
pub const SIZE: u32 = 0x200;

/// A `trun` of samples of these sizes, that begin at `offset` where there is
/// one. The offset is counted from the first byte of the media data, whose
/// place is `base` from where the offsets of the box count.
pub fn trun(sizes: &[u32], offset: Option<i64>, base: i64) -> Vec<u8> {
    let mut data = words(&[sizes.len() as u32]);
    if let Some(offset) = offset {
        data.extend(((offset + base) as i32).to_be_bytes());
    }
    data.extend(words(sizes));
    full(b"trun", 0, SIZE | u32::from(offset.is_some()), &data)
}

pub fn tfhd(track: u32, flags: u32, more: &[u8]) -> Vec<u8> {
    full(
        b"tfhd",
        0,
        flags,
        &[&track.to_be_bytes()[..], more].concat(),
    )
}

pub fn tfdt(time: u64) -> Vec<u8> {
    full(b"tfdt", 1, 0, &time.to_be_bytes())
}

/// Offsets count from the `moof`.
pub const FROM_MOOF: u32 = 0x2_0000;

/// A `moof` and its media data. `trafs` makes the content of the `traf`
/// boxes, given how far the media data are from the beginning of the `moof`.
pub fn fragment(trafs: impl Fn(i64) -> Vec<Vec<u8>>, media: &[u8]) -> Vec<u8> {
    let build = |base: i64| {
        let trafs = trafs(base).into_iter().flat_map(|traf| bx(b"traf", &traf));
        let mfhd = full(b"mfhd", 0, 0, &words(&[1]));
        bx(b"moof", &mfhd.into_iter().chain(trafs).collect::<Vec<u8>>())
    };
    let base = build(0).len() as i64 + 8;
    [build(base), bx(b"mdat", media)].concat()
}

/// A TrueHD access unit of `len` bytes, by its first words.
pub fn unit(len: usize, sync: bool, fill: u8) -> Vec<u8> {
    let mut unit = vec![fill; len];
    let words = (len / 2) as u16;
    unit[..2].copy_from_slice(&(0xf000 | words).to_be_bytes());
    if sync {
        unit[4..8].copy_from_slice(&[0xf8, 0x72, 0x6f, 0xba]);
    }
    unit
}

/// An E-AC-3 syncframe of `len` bytes, by its first fields.
pub fn syncframe(len: usize, fill: u8) -> Vec<u8> {
    let mut frame = vec![fill; len];
    frame[..2].copy_from_slice(&[0x0b, 0x77]);
    frame[2..4].copy_from_slice(&((len / 2 - 1) as u16).to_be_bytes());
    frame[5] = 16 << 3;
    frame
}

/// An AC-3 syncframe of 32 kbit/s at 48 kHz, which is 128 bytes long.
pub fn ac3_frame(fill: u8) -> Vec<u8> {
    let mut frame = vec![fill; 128];
    frame[..2].copy_from_slice(&[0x0b, 0x77]);
    frame[4] = 0;
    frame[5] = 8 << 3;
    frame
}

pub fn sizes(samples: &[Vec<u8>]) -> Vec<u32> {
    samples.iter().map(|sample| sample.len() as u32).collect()
}

/// Seven access units of several sizes, with a major sync now and then.
pub fn units() -> Vec<Vec<u8>> {
    [40, 300, 8, 62, 1000, 40, 12]
        .iter()
        .enumerate()
        .map(|(i, &len)| unit(len, i % 3 == 0, i as u8 + 1))
        .collect()
}

//! A writer of small Matroska files, with everything in them the reader has
//! to cope with, sound and otherwise. The fuzz crate builds its seeds with it
//! as well.
#![allow(dead_code)]

/// An element with its size in as few bytes as it takes.
pub fn el(id: u32, data: &[u8]) -> Vec<u8> {
    let len = (1..=8)
        .find(|len| (data.len() as u64) < (1 << (7 * len)) - 1)
        .unwrap();
    [&el_id(id)[..], &vint(data.len() as u64, len), data].concat()
}

fn el_id(id: u32) -> Vec<u8> {
    let bytes = id.to_be_bytes();
    let first = bytes.iter().position(|&b| b != 0).unwrap();
    bytes[first..].to_vec()
}

/// A variable-size integer of `len` bytes.
pub fn vint(value: u64, len: usize) -> Vec<u8> {
    let marked = value | 1 << (7 * len);
    marked.to_be_bytes()[8 - len..].to_vec()
}

/// An element that says it is `size` bytes, whatever it holds.
pub fn el_sized(id: u32, size: u64, data: &[u8]) -> Vec<u8> {
    [&el_id(id)[..], &vint(size, 8), data].concat()
}

/// An element of unknown size.
pub fn el_unknown(id: u32, data: &[u8]) -> Vec<u8> {
    [&el_id(id)[..], &[0xff], data].concat()
}

pub fn uint(id: u32, value: u64) -> Vec<u8> {
    let bytes = value.to_be_bytes();
    let first = bytes.iter().position(|&b| b != 0).unwrap_or(7);
    el(id, &bytes[first..])
}

pub const SEGMENT: u32 = 0x1853_8067;
pub const SEEK_HEAD: u32 = 0x114d_9b74;
pub const INFO: u32 = 0x1549_a966;
pub const TRACKS: u32 = 0x1654_ae6b;
pub const CLUSTER: u32 = 0x1f43_b675;
pub const CUES: u32 = 0x1c53_bb6b;
pub const VOID: u32 = 0xec;
pub const TIMESTAMP: u32 = 0xe7;
pub const SIMPLE_BLOCK: u32 = 0xa3;
pub const BLOCK_GROUP: u32 = 0xa0;
pub const BLOCK: u32 = 0xa1;
pub const BLOCK_DURATION: u32 = 0x9b;
pub const ENCODINGS: u32 = 0x6d80;
pub const ENCODING: u32 = 0x6240;
pub const TIMESTAMP_SCALE: u32 = 0x2a_d7b1;

pub const VIDEO: u64 = 1;
pub const AUDIO: u64 = 2;

pub fn ebml() -> Vec<u8> {
    let head = [
        uint(0x4286, 1),
        uint(0x42f7, 1),
        uint(0x42f2, 4),
        uint(0x42f3, 8),
        el(0x4282, b"matroska"),
        uint(0x4287, 4),
        uint(0x4285, 2),
    ];
    el(0x1a45_dfa3, &head.concat())
}

pub fn info(scale: u64) -> Vec<u8> {
    el(INFO, &uint(TIMESTAMP_SCALE, scale))
}

/// A `TrackEntry` whose UID is a thousand and its number.
pub fn track(number: u64, kind: u64, codec: &str, extra: &[u8]) -> Vec<u8> {
    let entry = [
        uint(0xd7, number),
        uint(0x73c5, 1000 + number),
        uint(0x83, kind),
        el(0x86, codec.as_bytes()),
        extra.to_vec(),
    ];
    el(0xae, &entry.concat())
}

/// `ContentEncodings` of one header stripping.
pub fn stripping(prefix: &[u8]) -> Vec<u8> {
    let compression = el(0x5034, &[uint(0x4254, 3), el(0x4255, prefix)].concat());
    el(ENCODINGS, &el(ENCODING, &compression))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lacing {
    None,
    Xiph,
    Fixed,
    Ebml,
}

/// The data of a `Block` or `SimpleBlock`.
pub fn block(number: u64, relative: i16, lacing: Lacing, frames: &[&[u8]]) -> Vec<u8> {
    let len = (1..=8).find(|len| number < (1 << (7 * len)) - 1).unwrap();
    let mut out = vint(number, len);
    out.extend(relative.to_be_bytes());
    out.push(match lacing {
        Lacing::None => 0,
        Lacing::Xiph => 0x02,
        Lacing::Fixed => 0x04,
        Lacing::Ebml => 0x06,
    });
    if lacing != Lacing::None {
        out.push((frames.len() - 1) as u8);
    }
    let sized = &frames[..frames.len() - 1];
    match lacing {
        Lacing::Xiph => {
            for frame in sized {
                out.extend(vec![0xff; frame.len() / 255]);
                out.push((frame.len() % 255) as u8);
            }
        }
        Lacing::Ebml => {
            let mut before = None;
            for frame in sized {
                let size = frame.len() as i64;
                match before.replace(size) {
                    None => out.extend(vint(size as u64, 3)),
                    // the shortest that holds it: -(2^(7n-1)-1) to 2^(7n-1)
                    Some(before) => {
                        let delta = size - before;
                        let half = |len: usize| (1i64 << (7 * len - 1)) - 1;
                        let len = (1..=8)
                            .find(|&len| (-half(len)..=half(len) + 1).contains(&delta))
                            .unwrap();
                        out.extend(vint((delta + half(len)) as u64, len));
                    }
                }
            }
        }
        Lacing::None | Lacing::Fixed => {}
    }
    out.extend(frames.concat());
    out
}

pub fn simple(number: u64, relative: i16, lacing: Lacing, frames: &[&[u8]]) -> Vec<u8> {
    el(SIMPLE_BLOCK, &block(number, relative, lacing, frames))
}

pub fn cluster(timestamp: u64, blocks: &[Vec<u8>]) -> Vec<u8> {
    el(
        CLUSTER,
        &[uint(TIMESTAMP, timestamp), blocks.concat()].concat(),
    )
}

/// A whole file: `head` and `clusters` in a `Segment` of known size.
pub fn file(tracks: &[Vec<u8>], clusters: &[Vec<u8>]) -> Vec<u8> {
    let body = [
        info(1_000_000),
        el(TRACKS, &tracks.concat()),
        clusters.concat(),
    ];
    [ebml(), el(SEGMENT, &body.concat())].concat()
}

/// The frames of a TrueHD or MLP stream (`mlp`) or of an E-AC-3 stream, by
/// the length each one states in its first bytes.
pub fn frames(stream: &[u8], mlp: bool) -> Vec<&[u8]> {
    let mut rest = stream;
    let mut frames = Vec::new();
    while rest.len() >= 4 {
        let len = if mlp {
            usize::from(u16::from_be_bytes([rest[0], rest[1]]) & 0xfff) * 2
        } else {
            (usize::from(u16::from_be_bytes([rest[2], rest[3]]) & 0x7ff) + 1) * 2
        };
        let (frame, after) = rest.split_at(len);
        frames.push(frame);
        rest = after;
    }
    assert!(rest.is_empty());
    frames
}

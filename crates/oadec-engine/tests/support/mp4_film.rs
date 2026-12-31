//! MP4 films around the streams of the repository, for the tests of the
//! engine and of the program.
#![allow(dead_code)]

#[path = "../../../oadec-mkv/tests/common/mod.rs"]
pub mod mkv;
#[path = "../../../oadec-mp4/tests/common/mod.rs"]
pub mod mp4;
use mp4::{
    FROM_MOOF, Trak, bx, fragment, full, last, mdhd, mvex, sizes, table, tfdt, tfhd, trun, words,
};

/// The number of the track the stream is in, beside a picture.
pub const TRACK: u32 = 2;

/// A stream cut into the samples of a track.
#[derive(Debug, Clone)]
pub struct Sound {
    pub codec: &'static [u8; 4],
    pub samples: Vec<Vec<u8>>,
    /// Ticks to a second, and to a sample of the track.
    pub timescale: u32,
    pub ticks: u32,
}

/// The stream `bytes`, which the repository calls `name`.
pub fn sound(name: &str, bytes: &[u8]) -> Sound {
    let ac3_family = name.ends_with("c3");
    let codec = match name.rsplit_once('.').unwrap().1 {
        "ac3" => b"ac-3",
        "ec3" => b"ec-3",
        _ => b"mlpa",
    };
    let samples = if codec == b"ac-3" {
        let (mut rest, mut samples) = (bytes, Vec::new());
        while !rest.is_empty() {
            let header = oadec_eac3::FrameHeader::parse(rest).unwrap();
            let (frame, after) = rest.split_at(header.frame_bytes);
            samples.push(frame.to_vec());
            rest = after;
        }
        samples
    } else {
        let frames = mkv::frames(bytes, !ac3_family);
        frames.into_iter().map(<[u8]>::to_vec).collect()
    };
    let at_44k = ["truehd-20-44k.thd", "truehd-51-88k.thd"].contains(&name);
    Sound {
        codec,
        samples,
        timescale: if at_44k { 44_100 } else { 48_000 },
        ticks: if ac3_family { 1536 } else { 40 },
    }
}

/// A film whose tables list the samples: the tracks, and the media data, in
/// which `each` samples of the sound stand behind `picture` bytes.
pub fn listed(sound: &Sound, each: usize, picture: usize) -> (Vec<Trak>, Vec<u8>) {
    let (mut media, mut sounds, mut pictures) = (Vec::new(), Vec::new(), Vec::new());
    for chunk in sound.samples.chunks(each) {
        pictures.push(media.len() as u64);
        media.resize(media.len() + picture, 0x5a);
        sounds.push(media.len() as u64);
        media.extend(chunk.concat());
    }
    let mut video = Trak::new(1, b"avc1", &vec![picture as u32; pictures.len()], 1);
    video.offsets = pictures;
    let mut audio = Trak::new(TRACK, sound.codec, &sizes(&sound.samples), each);
    audio.offsets = sounds;
    audio.mdhd = mdhd(sound.timescale);
    audio.stts = table(b"stts", 1, &[sound.samples.len() as u32, sound.ticks]);
    (vec![video, audio], media)
}

/// A film with its list of tracks before the media data, as a pipe wants it.
pub fn film(sound: &Sound) -> Vec<u8> {
    let (traks, media) = listed(sound, 3, 700);
    mp4::first(&traks, &[], &media)
}

/// The film with its list of tracks behind the media data.
pub fn film_listed_last(sound: &Sound) -> Vec<u8> {
    let (traks, media) = listed(sound, 3, 700);
    last(&traks, &[], &media)
}

/// The beginning of a film whose samples are all in fragments.
pub fn head(sound: &Sound) -> Vec<u8> {
    let mut trak = Trak::new(TRACK, sound.codec, &[], 1);
    trak.mdhd = mdhd(sound.timescale);
    let more = mvex(&[[TRACK, 1, sound.ticks, 0]]);
    mp4::first(&[trak], &more, &[])
}

/// A fragment of `samples`, the first of them at `time`.
pub fn part(samples: &[Vec<u8>], time: u64) -> Vec<u8> {
    let run = sizes(samples);
    let traf = |base| {
        [
            tfhd(TRACK, FROM_MOOF, &[]),
            tfdt(time),
            trun(&run, Some(0), base),
        ]
        .concat()
    };
    fragment(|base| vec![traf(base)], &samples.concat())
}

/// The fragments of a film, `each` samples to one.
pub fn parts(sound: &Sound, each: usize) -> Vec<Vec<u8>> {
    let chunks = sound.samples.chunks(each).enumerate();
    chunks
        .map(|(k, samples)| part(samples, (k * each) as u64 * u64::from(sound.ticks)))
        .collect()
}

/// The sound with a sample two bytes too long and the next as much too short:
/// both are damage, and the bytes of the track are what they were.
pub fn missized(sound: &Sound, at: usize) -> Sound {
    let mut sound = sound.clone();
    let two: Vec<u8> = sound.samples[at + 1].drain(..2).collect();
    sound.samples[at].extend(two);
    sound
}

/// An edit list of `[duration, media time, rate]`, the time -1 for an empty
/// stretch; durations are in thousandths of a second.
pub fn edits(entries: &[[i32; 3]]) -> Vec<u8> {
    let data: Vec<u32> = [entries.len() as u32]
        .into_iter()
        .chain(entries.iter().flatten().map(|word| word.cast_unsigned()))
        .collect();
    bx(b"edts", &full(b"elst", 0, 0, &words(&data)))
}

/// The usual rate of an edit.
pub const NORMAL: i32 = 0x1_0000;

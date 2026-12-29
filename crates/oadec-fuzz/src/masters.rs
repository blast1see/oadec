//! The masters the targets of `inspect` start from: a DAMF set and an ADM BWF
//! file, each as small as one with a bed channel and a moving object is.

/// What parts the three files of a set in an input: a control character no
/// text file of a set has. The audio, which can have it, comes last.
pub const PART: u8 = 0x1C;

const FRAMES: usize = 48;

const HEADER: &str = "\
version: 0.5.1
presentations:
  - type: home
    metadata: a.atmos.metadata
    audio: a.atmos.audio
    offset: 0.0
    fps: 24
    bedInstances:
      - channels:
          - channel: LFE
            ID: 3
    objects:
      - ID: 10
";

const METADATA: &str = "\
sampleRate: 48000
events:
  - ID: 3
    samplePos: 0
    active: true
  - ID: 10
    samplePos: 0
    active: true
    pos: [-1, 0.5, 0]
    zones: 'all' # of them
  - samplePos: 24
    pos: [1, 0.5, 0]
    gain: -6
  - ID: 10
    samplePos: 12
    active: false
    gain: \"-inf\"
";

/// The DAMF set, its files parted by [`PART`].
#[must_use]
pub fn damf() -> Vec<u8> {
    let mut out = HEADER.as_bytes().to_vec();
    out.push(PART);
    out.extend(METADATA.as_bytes());
    out.push(PART);
    out.extend(b"caff\0\x01\0\0desc\0\0\0\0\0\0\0\x20");
    out.extend(48_000f64.to_be_bytes());
    out.extend(b"lpcm");
    for word in [0u32, 6, 1, 2, 24] {
        out.extend(word.to_be_bytes());
    }
    out.extend(b"data");
    out.extend((4 + 6 * FRAMES as u64).to_be_bytes());
    out.extend([0; 4]);
    out.extend((0..6 * FRAMES).map(|n| n as u8));
    out
}

/// The way from the object `object` to its audio, and its blocks.
fn element(object: &str, kind: &str, id: &str, uid: &str, blocks: &str) -> String {
    format!(
        "<audioObject audioObjectID=\"{object}\" start=\"00:00:00.00000\" duration=\"00:00:00.00100\"><audioPackFormatIDRef>AP_{id}</audioPackFormatIDRef><audioTrackUIDRef>{uid}</audioTrackUIDRef></audioObject>
<audioPackFormat audioPackFormatID=\"AP_{id}\" typeDefinition=\"{kind}\"><audioChannelFormatIDRef>AC_{id}</audioChannelFormatIDRef></audioPackFormat>
<audioChannelFormat audioChannelFormatID=\"AC_{id}\" typeDefinition=\"{kind}\">{blocks}</audioChannelFormat>
<audioStreamFormat audioStreamFormatID=\"AS_{id}\"><audioChannelFormatIDRef>AC_{id}</audioChannelFormatIDRef></audioStreamFormat>
<audioTrackFormat audioTrackFormatID=\"AT_{id}_01\"><audioStreamFormatIDRef>AS_{id}</audioStreamFormatIDRef></audioTrackFormat>
<audioTrackUID UID=\"{uid}\" sampleRate=\"48000\" bitDepth=\"24\"><audioTrackFormatIDRef>AT_{id}_01</audioTrackFormatIDRef><audioPackFormatIDRef>AP_{id}</audioPackFormatIDRef></audioTrackUID>
"
    )
}

/// The ADM BWF file: RIFF, or RF64 with its sizes in a `ds64` chunk.
#[must_use]
pub fn adm(long: bool) -> Vec<u8> {
    let block = |start: &str, length: &str| {
        format!(
            "<audioBlockFormat rtime=\"{start}\" duration=\"{length}\"><position coordinate=\"X\">0.5</position><position coordinate=\"Y\">1</position></audioBlockFormat>"
        )
    };
    let blocks = block("00:00:00.00000", "00:00:00.00050")
        + &block("00:00:00.00050", "00:00:00.00024S48000");
    let axml = format!(
        "<?xml version=\"1.0\"?><!-- -->\n<ebuCoreMain><format><audioFormatExtended>
<audioProgramme audioProgrammeID=\"APR_1001\"><audioContentIDRef>ACO_1001</audioContentIDRef></audioProgramme>
<audioContent audioContentID=\"ACO_1001\"><audioObjectIDRef>AO_1001</audioObjectIDRef><audioObjectIDRef>AO_100b</audioObjectIDRef></audioContent>
{}{}</audioFormatExtended></format></ebuCoreMain>",
        element(
            "AO_1001",
            "DirectSpeakers",
            "00011001",
            "ATU_00000001",
            "<audioBlockFormat><speakerLabel>RC_LFE</speakerLabel></audioBlockFormat>"
        ),
        element("AO_100b", "Objects", "00031001", "ATU_00000002", &blocks),
    );
    let mut chna = vec![2, 0, 2, 0];
    for (column, id) in [(1u8, "00011001"), (2, "00031001")] {
        chna.extend([column, 0]);
        chna.extend(format!("ATU_0000000{column}AT_{id}_01AP_{id}\0").bytes());
    }
    let mut fmt = vec![1, 0, 2, 0];
    fmt.extend(48_000u32.to_le_bytes());
    fmt.extend((48_000u32 * 6).to_le_bytes());
    fmt.extend([6, 0, 24, 0]);
    let mut body = Vec::new();
    for (name, bytes) in [
        (b"fmt ", fmt),
        (b"data", vec![0; 6 * FRAMES]),
        (b"axml", axml.into_bytes()),
        (b"chna", chna),
    ] {
        body.extend(name);
        let size = bytes.len() as u32;
        let held = long && name == b"data";
        body.extend(if held { u32::MAX } else { size }.to_le_bytes());
        body.extend(&bytes);
        body.resize(body.len().next_multiple_of(2), 0);
    }
    let mut out = Vec::new();
    if long {
        out.extend(b"RF64\xFF\xFF\xFF\xFFWAVEds64\x1C\0\0\0");
        out.extend((body.len() as u64 + 40).to_le_bytes());
        out.extend((6 * FRAMES as u64).to_le_bytes());
        out.extend([0; 12]);
    } else {
        out.extend(b"RIFF");
        out.extend((body.len() as u32 + 4).to_le_bytes());
        out.extend(b"WAVE");
    }
    out.extend(body);
    out
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use oadec_spatial::inspect::{Class, check_adm, check_damf};

    /// A seed with an error of its own would hide those a change makes.
    #[test]
    fn the_masters_the_targets_start_from_have_no_error() {
        let set = super::damf();
        let mut parts = set.splitn(3, |&b| b == super::PART);
        let (header, metadata) = (parts.next().unwrap(), parts.next().unwrap());
        let audio = parts.next().map(Cursor::new);
        let mut reports = vec![check_damf(header, Cursor::new(metadata), audio).unwrap()];
        reports.extend([false, true].map(|l| check_adm(Cursor::new(super::adm(l))).unwrap()));
        for report in reports {
            assert_eq!(report.count(Class::Error), 0, "{report:?}");
        }
    }
}

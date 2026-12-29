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
          - name: Low
            channel: LFE
            ID: 3
    objects:
      - name: \"One\\r\"
        ID: 10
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
  - ID: 10
    samplePos: 40
    active: true
  - ID: \t10
    samplePos: 30\t# before it
    active: false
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

/// The set with a `desc` chunk of 16 bytes, which the next chunk follows.
#[must_use]
pub fn damf_short() -> Vec<u8> {
    let mut out = damf();
    let start = out.windows(4).position(|w| w == b"desc").expect("a chunk") + 4;
    out[start + 7] = 16;
    out.drain(start + 24..start + 40);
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

/// What of an ADM BWF file is not as it is in most.
#[derive(Debug, Clone, Copy, Default)]
pub struct Odd {
    /// RF64 with its sizes in a `ds64` chunk, and not RIFF.
    pub long: bool,
    /// A comment longer than a tag can be.
    pub comment: bool,
    /// `ds64`, `fmt ` of the extensible form and `chna` too short for what is
    /// read of them, each with a chunk after it.
    pub short: bool,
}

/// The ADM BWF file.
#[must_use]
pub fn adm(odd: Odd) -> Vec<u8> {
    let long = odd.long;
    let block = |start: &str, length: &str| {
        format!(
            "<audioBlockFormat rtime=\"{start}\" duration=\"{length}\"><position coordinate=\"X\">0.5</position><position coordinate=\"Y\"><![CDATA[1]]></position></audioBlockFormat>"
        )
    };
    let blocks = block("00:00:00.00000", "00:00:00.00050")
        + &block("00:00:00.00050", "00:00:00.00024S48000");
    let axml = format!(
        "<?xml version=\"1.0\"?><!-- {}-->\n<ebuCoreMain><format><audioFormatExtended>
<audioProgramme audioProgrammeID=\"APR_1001\"><audioContentIDRef>ACO_1001</audioContentIDRef></audioProgramme>
<audioContent audioContentID=\"ACO_1001\"><audioObjectIDRef>AO_1001</audioObjectIDRef><audioObjectIDRef>AO_100b</audioObjectIDRef></audioContent>
{}{}</audioFormatExtended></format></ebuCoreMain>",
        "a>".repeat(if odd.comment { 1 << 15 } else { 0 }),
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
    if odd.short {
        chna.truncate(2);
        fmt[..2].copy_from_slice(&[0xFE, 0xFF]);
    }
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
        let held = long && !odd.short && name == b"data";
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
        if odd.short {
            out[16] = 16;
            out.truncate(36);
        }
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

    use oadec_spatial::inspect::{Class, Rule, check_adm, check_damf};

    use super::Odd;

    /// A seed with an error of its own would hide those a change makes.
    #[test]
    fn the_masters_the_targets_start_from_have_no_error() {
        let set = super::damf();
        let mut parts = set.splitn(3, |&b| b == super::PART);
        let (header, metadata) = (parts.next().unwrap(), parts.next().unwrap());
        let audio = parts.next().map(Cursor::new);
        let mut reports = vec![check_damf(header, Cursor::new(metadata), audio).unwrap()];
        let adm = |long, comment, short| {
            let odd = Odd {
                long,
                comment,
                short,
            };
            check_adm(Cursor::new(super::adm(odd))).unwrap()
        };
        reports
            .extend([(false, false), (true, false), (false, true)].map(|(l, c)| adm(l, c, false)));
        for report in reports {
            assert_eq!(report.count(Class::Error), 0, "{report:?}");
        }
        // but for those that are there for it
        for long in [false, true] {
            let report = adm(long, false, true);
            assert!(
                report.counts().contains_key(&Rule::AudioFormat),
                "{report:?}"
            );
            assert!(report.counts().contains_key(&Rule::AudioSize), "{report:?}");
        }
        let set = super::damf_short();
        let mut parts = set.splitn(3, |&b| b == super::PART);
        let (header, metadata) = (parts.next().unwrap(), parts.next().unwrap());
        let audio = parts.next().map(Cursor::new);
        let report = check_damf(header, Cursor::new(metadata), audio).unwrap();
        let found: Vec<_> = report.counts().keys().collect();
        assert!(found.contains(&&Rule::AudioFormat), "{report:?}");
    }
}

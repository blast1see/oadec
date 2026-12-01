//! Round 7, stop 1: the container syntax held to ETSI TS 102 366 V1.4.1,
//! Annex H, where the parser is looser than the clause, and the protection
//! block told apart from the payloads before it.
//!
//! Every vector is a bit string written out by hand from the syntax of
//! clause H.2.1 (Evolution: from the syntax oadec documents for it, which no
//! public standard prints), field by field, with the field named beside its
//! bits. No writer of this repository builds them: a writer and a reader
//! that share a rule agree whether or not the rule is right.
//!
//! They were written red at stop 1, before the parser was changed, and
//! three of them held what it already did and has to go on doing: the
//! escapes of the payload id, the version and the key, and a container cut
//! inside a payload refused.

use oadec_emdf::container::{
    self, Container, ContainerError, EMDF_SYNCWORD, Protection, ProtectionStatus,
};

/// The bytes of a bit string written out by hand, most significant bit
/// first; anything but `0` and `1` is a separator, and the last byte is
/// filled with zeroes.
fn bits(s: &str) -> Vec<u8> {
    let mut out = Vec::new();
    for (i, c) in s.chars().filter(|c| matches!(c, '0' | '1')).enumerate() {
        if i % 8 == 0 {
            out.push(0);
        }
        if c == '1' {
            *out.last_mut().unwrap() |= 0x80 >> (i % 8);
        }
    }
    out
}

/// A container body as it stands in an E-AC-3 skip field: the sync word
/// 0x5838 and the 16-bit `emdf_container_length` of clause H.2.1.1 in front
/// of it, the length being every byte of the body.
fn in_skip_field(body: &[u8]) -> Vec<u8> {
    let mut out = EMDF_SYNCWORD.to_be_bytes().to_vec();
    out.extend((body.len() as u16).to_be_bytes());
    out.extend(body);
    out
}

/// Both carriages of one body: as an Evolution frame and behind its sync
/// word and length.
fn both(body: &[u8]) -> [(&'static str, Result<Container, ContainerError>); 2] {
    [
        ("evolution", container::parse_evolution(body)),
        (
            "emdf",
            container::parse_emdf_with_sync(&in_skip_field(body)).map(|(c, _)| c),
        ),
    ]
}

/// `emdf_payload_size` of five groups (clause H.2.1.2.1). Read as the clause
/// reads it the size is 0x00_FEFE_FF01 plus the group offset of Table H.2.2,
/// 2^8 + 2^16 + 2^24 + 2^32: 0x2_0000_0001 bytes, past 32 bits. Added and
/// shifted in 32 bits it wraps to 1, and the byte behind it opens as a
/// payload of one byte. A size that does not fit is a broken container.
///
/// ```text
/// 00                       emdf_version 0
/// 000                      key_id 0
/// 00001                    emdf_payload_id 1
/// 0 0 0 0                  smploffste, duratione, groupide, codecdatae
/// 1                        discard_unknown_payload: the config ends
/// 00000000 1               emdf_payload_size, group 1, read_more 1
/// 11111110 1               group 2
/// 11111110 1               group 3
/// 11111111 1               group 4
/// 00000001 0               group 5, read_more 0
/// 10101011                 the byte a size of 1 would take
/// 00000                    emdf_payload_id 0: the end of the payloads
/// 01 00                    protection lengths: 8 bits primary, none secondary
/// 01011010                 protection_bits_primary
/// 000                      fill to the byte (85 bits, 11 bytes)
/// ```
#[test]
fn a_payload_size_of_five_groups_does_not_wrap() {
    let body = bits(
        "00 000 00001 0000 1 \
         00000000 1 11111110 1 11111110 1 11111111 1 00000001 0 \
         10101011 00000 01 00 01011010",
    );
    assert_eq!(body.len(), 11);
    for (carriage, read) in both(&body) {
        assert!(
            matches!(read, Err(ContainerError::Malformed(_))),
            "{carriage}: {read:?}"
        );
    }
}

/// The Evolution `smploffst` is `variable_bits_max(11, 2)`: two groups at
/// most. Class K, no S: no public standard prints the Evolution syntax; the
/// field is as `container.rs` documents it, and as truehdd reads it. Here
/// the second group sets `read_more`, asking for a third the field may not
/// have. Before round 7 the flag was read and dropped, the value of two
/// groups, ((5 + 1) << 11) + 3 = 12291, taken, and the container opened.
///
/// ```text
/// 00 000                   evo_version 0, key_id 0
/// 01011                    payload id 11
/// 1                        smploffste
/// 00000000101 1            smploffst group 1: 5, read_more 1
/// 00000000011 1            group 2: 3, read_more 1 -- a third group asked for
/// 0 0 0                    duratione, groupide, codecdatae
/// 1                        discard_unknown_payload
/// 00000001 0               payload size 1
/// 10101011                 the payload byte
/// 00000                    the end of the payloads
/// 01 00 01011010           an 8-bit primary word, no secondary
/// ```
#[test]
fn a_variable_field_that_asks_for_a_group_past_its_limit_is_refused() {
    let body = bits(
        "00 000 01011 1 00000000101 1 00000000011 1 000 1 \
         00000001 0 10101011 00000 01 00 01011010",
    );
    let read = container::parse_evolution(&body);
    assert!(
        matches!(read, Err(ContainerError::Malformed(_))),
        "{read:?}"
    );
}

/// `emdf_payload_id` 0x1F is followed by `variable_bits(5)`, which is added
/// to it (clause H.2.1.2.0): 31 + 0 = 31, 31 + 1 = 32, and with two groups
/// 31 + ((0 + 1) << 5) + 0 = 63. The configuration and the payload byte
/// after the escape are read in their place. It held before round 7, and
/// holds after it.
///
/// ```text
/// 00 000                   version 0, key_id 0
/// 11111 <escape>           payload id 0x1F and variable_bits(5)
/// 0000 1                   no sample offset, duration, group id, codec data; discarded
/// 00000001 0               payload size 1
/// 11000011                 the payload byte, 0xC3
/// 00000                    the end
/// 01 00 01011010           an 8-bit primary word
/// ```
#[test]
fn payload_id_31_and_above_reads_the_escape() {
    for (escape, id) in [
        ("00000 0", 31),
        ("00001 0", 32),
        ("00000 1 00000 0", 63),
        ("00000 1 11111 0", 94),
    ] {
        let body = bits(&format!(
            "00 000 11111 {escape} 0000 1 00000001 0 11000011 00000 01 00 01011010"
        ));
        for (carriage, read) in both(&body) {
            let c = read.unwrap_or_else(|e| panic!("{carriage}, id {id}: {e}"));
            assert_eq!(c.payloads.len(), 1, "{carriage}, id {id}");
            assert_eq!(c.payloads[0].id, id, "{carriage}");
            assert_eq!(c.payloads[0].data, [0xC3], "{carriage}, id {id}");
            assert_eq!(c.protection.primary, [0x5A], "{carriage}, id {id}");
        }
    }
}

/// `emdf_version` 3 is followed by `variable_bits(2)` and `key_id` 7 by
/// `variable_bits(3)`, each added to it (clause H.2.1.2.0): version 3 + 1 =
/// 4 and key 7 + 5 = 12; with two groups, 3 + ((0 + 1) << 2) + 0 = 7 and
/// 7 + ((0 + 1) << 3) + 0 = 15; and with a group of 0 the value itself.
/// It held before round 7, and holds after it.
///
/// ```text
/// 11 <variable_bits(2)>    emdf_version
/// 111 <variable_bits(3)>   key_id
/// 00000                    no payload
/// 01 00 01011010           an 8-bit primary word
/// ```
#[test]
fn version_3_and_key_7_read_their_escapes() {
    for (version_bits, version, key_bits, key) in [
        ("01 0", 4, "101 0", 12),
        ("00 1 00 0", 7, "000 1 000 0", 15),
        ("00 0", 3, "000 0", 7),
    ] {
        let body = bits(&format!(
            "11 {version_bits} 111 {key_bits} 00000 01 00 01011010"
        ));
        for (carriage, read) in both(&body) {
            let c = read.unwrap_or_else(|e| panic!("{carriage}, version {version}: {e}"));
            assert_eq!((c.version, c.key_id), (version, key), "{carriage}");
            assert!(c.payloads.is_empty(), "{carriage}");
            assert_eq!(c.protection.primary, [0x5A], "{carriage}");
        }
    }
}

/// One payload of two bytes, whole, then the end of the payloads and the
/// codes of a 32-bit primary word, of which one byte is there: the data ends
/// seven fill bits later, inside the second byte of the word. The payload is
/// not what was cut. Before round 7 the read of the word failed and the
/// whole container went, payload and all, as one that ran past its data.
/// Now the error says that the protection is cut and hands the container
/// back with its payload as it stands, the word it could not read left
/// empty and its codes and offset kept. It stays an error (decision K12 and
/// the lead's ruling at stop 2), so that no reader of containers takes the
/// payload for metadata delivered whole; the status is `Truncated` without a
/// field (decision K13).
///
/// ```text
/// 00 000                   version 0, key_id 0
/// 01011                    payload id 11
/// 0000 1                   no sample offset, duration, group id, codec data; discarded
/// 00000010 0               payload size 2
/// 10101010 10111011        the payload, 0xAA 0xBB
/// 00000                    the end of the payloads
/// 10 00                    a primary word of 32 bits, no secondary
/// 11001100                 its first byte, 0xCC
/// 0000000                  fill: the data ends (57 bits, 8 bytes)
/// ```
#[test]
fn a_container_cut_inside_its_protection_word_keeps_its_complete_payloads_and_says_so() {
    let body = bits("00 000 01011 0000 1 00000010 0 10101010 10111011 00000 10 00 11001100");
    assert_eq!(body.len(), 8);
    for (carriage, read) in both(&body) {
        let Err(ContainerError::ProtectionTruncated(c)) = read else {
            panic!("{carriage}: {read:?}");
        };
        assert_eq!(
            c.protection.status,
            ProtectionStatus::Truncated,
            "{carriage}"
        );
        assert_eq!(
            (c.protection.primary_code, c.protection.secondary_code),
            (2, 0),
            "{carriage}"
        );
        assert_eq!(c.protection.bits_offset, 49, "{carriage}");
        assert!(c.protection.primary.is_empty(), "{carriage}");
        assert_eq!(c.payloads.len(), 1, "{carriage}");
        assert_eq!(c.payloads[0].id, container::PAYLOAD_ID_OAMD, "{carriage}");
        assert_eq!(c.payloads[0].data, [0xAA, 0xBB], "{carriage}");
    }
}

/// A container cut inside a payload is broken, as it always was: the payload
/// is not whole, and nothing of it is handed out. Two cuts: the data ends
/// after one byte of a payload of four (the size runs past the data), and
/// it ends one bit into the field that gives the size.
///
/// ```text
/// 00 000 01011 0000 1      version, key_id, payload id 11, a config of five bits
/// 00000100 0               payload size 4
/// 10101010                 one byte of the four, and the data ends (32 bits)
///
/// 00 000 01011 0000 1      the same fifteen bits
/// 0                        the first bit of the size, and the data ends (16 bits)
/// ```
#[test]
fn a_container_cut_inside_a_payload_is_still_refused() {
    let in_payload = bits("00 000 01011 0000 1 00000100 0 10101010");
    let in_size = bits("00 000 01011 0000 1 0");
    assert_eq!((in_payload.len(), in_size.len()), (4, 2));
    for body in [in_payload, in_size] {
        let evolution = container::parse_evolution(&body);
        assert!(evolution.is_err(), "{evolution:?}");
        // behind a sync word the length is the bytes there are
        let emdf = container::parse_emdf_with_sync(&in_skip_field(&body));
        assert!(emdf.is_err(), "{emdf:?}");
    }
}

/// `protection_length_primary` 00 is reserved (Table H.2.5), and the parser
/// reads it as no word. The status says the length is the reserved one, and
/// the container opens as it always did (decision K15). Not one of the
/// fourteen tests of plan section 6.
///
/// ```text
/// 00 000 00000             version 0, key_id 0, no payload
/// 00 00                    primary length coded 00, no secondary
/// 000                      fill (14 bits, 2 bytes)
/// ```
#[test]
fn the_reserved_primary_length_is_marked() {
    let body = bits("00 000 00000 00 00");
    for (carriage, read) in both(&body) {
        let c = read.unwrap_or_else(|e| panic!("{carriage}: {e}"));
        assert_eq!(c.protection.primary_code, 0, "{carriage}");
        assert!(c.protection.primary.is_empty(), "{carriage}");
        assert_eq!(
            c.protection.status,
            ProtectionStatus::ReservedLength,
            "{carriage}"
        );
    }
}

/// The protection status is new, and `emdf --dump` prints a container's
/// protection with `{:?}`: what it prints is what it printed before the
/// field was added.
#[test]
fn a_protection_prints_as_it_printed() {
    let p = Protection {
        primary: vec![0x5A],
        secondary: Vec::new(),
        bits_offset: 14,
        primary_code: 1,
        secondary_code: 0,
        status: ProtectionStatus::Truncated,
    };
    assert_eq!(
        format!("{p:?}"),
        "Protection { primary: [90], secondary: [], bits_offset: 14, primary_code: 1, secondary_code: 0 }"
    );
    // and a container that opens says nothing was checked
    let c = container::parse_evolution(&bits("00 000 00000 01 00 01011010")).unwrap();
    assert_eq!(c.protection.status, ProtectionStatus::NotChecked);
    assert_eq!(c.protection.bits_offset, 14);
}

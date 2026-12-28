//! CRC-8 and CRC-16 in the convention used by the TrueHD bitstream.
//!
//! For every data bit (most significant bit first) the register is shifted left,
//! reduced by the polynomial when the bit that fell out was set, and then the data
//! bit is XORed into the least significant position. Processing eight bits this way
//! equals shifting the register eight times and XORing the whole byte, which is what
//! the byte tables implement. This differs from the textbook CRC (where the data byte
//! is XORed *before* shifting) only by where the data enters the register.

/// Returns bit `pos` (MSB-first numbering) of `data`.
#[inline]
const fn bit_at(data: &[u8], pos: usize) -> bool {
    (data[pos / 8] >> (7 - (pos % 8))) & 1 != 0
}

/// Table-driven CRC-8 with a run-time polynomial.
#[derive(Debug, Clone, Copy)]
pub struct Crc8 {
    poly: u8,
    /// `slices[k][x]` is the register `x` after `k + 1` bytes of zeros:
    /// `slices[0]` is the byte table, and each of the others the byte table
    /// applied to the one before it. A byte that entered the register
    /// `k + 1` bytes ago has become `slices[k]` of itself, and the register
    /// is the XOR of what each byte has become, so eight bytes are eight
    /// look-ups that do not wait for one another.
    slices: [[u8; 256]; 8],
    /// Whether the register is the same after 255 bits of zeros, whatever it
    /// held: x^255 is 1, as it is for both polynomials of the bitstream.
    comes_round: bool,
}

/// Bytes [`Crc8::update_lanes`] takes side by side: x^256, the weight of a
/// byte against the one this many later, is x where x^255 is 1.
const LANES: usize = 32;

/// The least bytes taken in lanes: over fewer the steps are as fast.
const LANED: usize = 4 * LANES;

impl Crc8 {
    /// Builds the byte table for `poly` (the low eight coefficients of the generator).
    #[must_use]
    pub const fn new(poly: u8) -> Self {
        let mut table = [0u8; 256];
        let mut i = 0;
        while i < 256 {
            table[i] = Self::shift_only(poly, i as u8, 8);
            i += 1;
        }
        let mut slices = [[0u8; 256]; 8];
        slices[0] = table;
        let mut k = 1;
        while k < 8 {
            let mut i = 0;
            while i < 256 {
                slices[k][i] = table[slices[k - 1][i] as usize];
                i += 1;
            }
            k += 1;
        }
        Self {
            poly,
            slices,
            // the register is linear in what it held: 1 stands for all of it
            comes_round: Self::shift_only(poly, 1, 255) == 1,
        }
    }

    const fn shift_only(poly: u8, mut value: u8, steps: usize) -> u8 {
        let mut i = 0;
        while i < steps {
            let msb = value >> 7;
            value <<= 1;
            if msb != 0 {
                value ^= poly;
            }
            i += 1;
        }
        value
    }

    /// The generator polynomial (without the implicit x^8 term).
    #[must_use]
    pub const fn poly(&self) -> u8 {
        self.poly
    }

    /// Advances the register by one data bit.
    #[inline]
    #[must_use]
    pub const fn step_bit(&self, crc: u8, bit: bool) -> u8 {
        Self::shift_only(self.poly, crc, 1) ^ (bit as u8)
    }

    /// Advances the register by one data byte.
    #[inline]
    #[must_use]
    pub const fn update_byte(&self, crc: u8, byte: u8) -> u8 {
        self.slices[0][crc as usize] ^ byte
    }

    /// Advances the register over `bytes`: what [`Crc8::update_byte`] gives
    /// over the same bytes, one by one.
    #[must_use]
    pub fn update_bytes(&self, crc: u8, bytes: &[u8]) -> u8 {
        if self.comes_round && bytes.len() >= LANED {
            self.update_lanes(crc, bytes)
        } else {
            self.update_steps(crc, bytes)
        }
    }

    /// [`Crc8::update_bytes`] with a register for each of [`LANES`] bytes that
    /// stand side by side. From a byte to the next of its lane is a shift by
    /// one bit, as `comes_round` says, which all lanes do at once and without
    /// a table. In the end the registers are bytes that follow one another.
    fn update_lanes(&self, crc: u8, bytes: &[u8]) -> u8 {
        let (head, body) = bytes.split_at(bytes.len() % LANES);
        let mut lanes = [0u8; LANES];
        lanes[LANES - 1] = self.update_steps(crc, head);
        for block in body.as_chunks::<LANES>().0 {
            for (lane, &b) in lanes.iter_mut().zip(block) {
                let fell_out = if *lane >= 0x80 { self.poly } else { 0 };
                *lane = (*lane << 1) ^ fell_out ^ b;
            }
        }
        self.update_steps(0, &lanes)
    }

    /// [`Crc8::update_bytes`], eight at a step.
    ///
    /// A byte at a time, every byte waits for the look-up of the one before
    /// it. Eight at a step, the register and seven bytes are looked up side
    /// by side, each in the table of the zeros that follow it. What the bytes
    /// give is summed first, so that a step waits for the register of the one
    /// before it with one look-up and one XOR only.
    ///
    /// The bytes over whole eights come first, as the end of eight that begin
    /// with zeros. The register is XORed onto the byte right before them.
    fn update_steps(&self, mut crc: u8, bytes: &[u8]) -> u8 {
        let t = &self.slices;
        let given = |b: &[u8; 8]| {
            (t[6][b[0] as usize] ^ t[5][b[1] as usize])
                ^ (t[4][b[2] as usize] ^ t[3][b[3] as usize])
                ^ (t[2][b[4] as usize] ^ t[1][b[5] as usize])
                ^ (t[0][b[6] as usize] ^ b[7])
        };
        let Some(first) = bytes.first_chunk::<8>() else {
            for &b in bytes {
                crc = self.update_byte(crc, b);
            }
            return crc;
        };
        let (head, eights) = bytes.split_at(bytes.len() % 8);
        let bits = 8 * head.len();
        let zeros_and_head = u64::from_be_bytes(*first) >> 1 >> (63 - bits);
        crc = given(&(zeros_and_head ^ (u64::from(crc) << bits)).to_be_bytes());
        for b in eights.as_chunks::<8>().0 {
            crc = given(b) ^ t[7][crc as usize];
        }
        crc
    }

    /// Advances the register over `len_bits` bits of `data` starting at `start_bit`
    /// (any alignment).
    ///
    /// # Panics
    /// Panics if the bit range lies outside `data`.
    #[must_use]
    pub fn update_bits(&self, mut crc: u8, data: &[u8], start_bit: usize, len_bits: usize) -> u8 {
        let end = start_bit + len_bits;
        assert!(end <= data.len() * 8, "bit range outside the data");
        let mut pos = start_bit;
        while pos < end && !pos.is_multiple_of(8) {
            crc = self.step_bit(crc, bit_at(data, pos));
            pos += 1;
        }
        while pos + 8 <= end {
            crc = self.update_byte(crc, data[pos / 8]);
            pos += 8;
        }
        while pos < end {
            crc = self.step_bit(crc, bit_at(data, pos));
            pos += 1;
        }
        crc
    }
}

/// Table-driven CRC-16 with a run-time polynomial.
#[derive(Debug, Clone, Copy)]
pub struct Crc16 {
    poly: u16,
    /// `slices[k][x]` is the register that held the byte `x` in its low
    /// half, after `k + 2` bytes of zeros. `slices[0]` is the byte table,
    /// which is that for the byte in the high half after one. A byte that
    /// entered the register some bytes ago has become one of these of
    /// itself, the two halves of the register have each become one, and the
    /// register is the XOR of them all.
    slices: [[u16; 256]; 8],
}

impl Crc16 {
    /// Builds the byte table for `poly` (the low sixteen coefficients of the generator).
    #[must_use]
    pub const fn new(poly: u16) -> Self {
        let mut table = [0u16; 256];
        let mut i = 0;
        while i < 256 {
            table[i] = Self::shift_only(poly, (i as u16) << 8, 8);
            i += 1;
        }
        let mut slices = [[0u16; 256]; 8];
        slices[0] = table;
        let mut k = 1;
        while k < 8 {
            let mut i = 0;
            while i < 256 {
                // the register over one more byte of zeros
                let r = slices[k - 1][i];
                slices[k][i] = table[(r >> 8) as usize] ^ (r << 8);
                i += 1;
            }
            k += 1;
        }
        Self { poly, slices }
    }

    const fn shift_only(poly: u16, mut value: u16, steps: usize) -> u16 {
        let mut i = 0;
        while i < steps {
            let msb = value >> 15;
            value <<= 1;
            if msb != 0 {
                value ^= poly;
            }
            i += 1;
        }
        value
    }

    /// The generator polynomial (without the implicit x^16 term).
    #[must_use]
    pub const fn poly(&self) -> u16 {
        self.poly
    }

    /// Advances the register by one data bit.
    #[inline]
    #[must_use]
    pub const fn step_bit(&self, crc: u16, bit: bool) -> u16 {
        Self::shift_only(self.poly, crc, 1) ^ (bit as u16)
    }

    /// Advances the register by one data byte.
    #[inline]
    #[must_use]
    pub const fn update_byte(&self, crc: u16, byte: u8) -> u16 {
        self.slices[0][(crc >> 8) as usize] ^ (crc << 8) ^ (byte as u16)
    }

    /// Advances the register over `bytes`, eight at a step and the rest one
    /// by one: what [`Crc16::update_byte`] gives over the same bytes.
    ///
    /// After eight bytes the high half of the register has been through
    /// nine bytes of zeros and the low half through eight, the first byte
    /// through seven, and so on down to the last two, which have not left
    /// the register yet.
    #[must_use]
    pub fn update_bytes(&self, mut crc: u16, bytes: &[u8]) -> u16 {
        let t = &self.slices;
        let (eights, rest) = bytes.as_chunks::<8>();
        for b in eights {
            crc = t[7][(crc >> 8) as usize]
                ^ t[6][(crc & 0xFF) as usize]
                ^ t[5][b[0] as usize]
                ^ t[4][b[1] as usize]
                ^ t[3][b[2] as usize]
                ^ t[2][b[3] as usize]
                ^ t[1][b[4] as usize]
                ^ t[0][b[5] as usize]
                ^ (u16::from(b[6]) << 8)
                ^ u16::from(b[7]);
        }
        for &b in rest {
            crc = self.update_byte(crc, b);
        }
        crc
    }

    /// Advances the register over `len_bits` bits of `data` starting at `start_bit`.
    ///
    /// # Panics
    /// Panics if the bit range lies outside `data`.
    #[must_use]
    pub fn update_bits(&self, mut crc: u16, data: &[u8], start_bit: usize, len_bits: usize) -> u16 {
        let end = start_bit + len_bits;
        assert!(end <= data.len() * 8, "bit range outside the data");
        let mut pos = start_bit;
        while pos < end && !pos.is_multiple_of(8) {
            crc = self.step_bit(crc, bit_at(data, pos));
            pos += 1;
        }
        while pos + 8 <= end {
            crc = self.update_byte(crc, data[pos / 8]);
            pos += 8;
        }
        while pos < end {
            crc = self.step_bit(crc, bit_at(data, pos));
            pos += 1;
        }
        crc
    }
}

/// CRC-8 of the TrueHD restart header (generator x^8 + x^4 + x^3 + x^2 + 1), initial
/// register 0, covering the header from the restart sync word up to the CRC field.
pub const CRC8_RESTART: Crc8 = Crc8::new(0x1D);

/// CRC-8 of a TrueHD substream segment (generator x^8 + x^6 + x^5 + x + 1).
pub const CRC8_SUBSTREAM: Crc8 = Crc8::new(0x63);

/// Initial register for [`CRC8_SUBSTREAM`] when the whole segment (all bytes before
/// the parity and CRC bytes) is fed through [`Crc8::update_bytes`].
pub const CRC8_SUBSTREAM_INIT: u8 = 0xA2;

/// CRC-16 of the TrueHD major sync information (generator x^16 + x^5 + x^3 + x^2 + 1),
/// initial register 0.
pub const CRC16_MAJOR_SYNC: Crc16 = Crc16::new(0x002D);

#[cfg(test)]
mod tests {
    use super::*;

    /// Deterministic pseudo-random bytes for the equivalence tests.
    fn noise(seed: u32, len: usize) -> Vec<u8> {
        let mut s = seed;
        (0..len)
            .map(|_| {
                s = s.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                (s >> 24) as u8
            })
            .collect()
    }

    /// The major-sync polynomial, pinned by its answers.
    ///
    /// A mutation pass changed it from 0x002D to 0x002F and every test still
    /// passed: the only places it was used both wrote and checked with the same
    /// constant, so the two moved together and nothing disagreed. What breaks
    /// that circle is a value written down rather than computed at test time.
    ///
    /// Note which CRC this is. `update_byte` puts the message byte into the low
    /// end of the register after the shift — `table[crc >> 8] ^ (crc << 8) ^
    /// byte` — where the textbook MSB-first form puts it into the table index,
    /// `(crc << 8) ^ table[(crc >> 8) ^ byte]`. The two agree on a message with
    /// its own CRC appended, which is why the E-AC-3 frame check works either
    /// way, and they disagree on a message alone. TrueHD's major sync compares
    /// against a stored value rather than checking for a zero remainder, so it
    /// is the message-alone answer that has to be right, and these are it.
    #[test]
    fn the_major_sync_polynomial_is_the_one_that_reads_real_streams() {
        assert_eq!(CRC16_MAJOR_SYNC.update_bytes(0, b""), 0x0000);
        assert_eq!(CRC16_MAJOR_SYNC.update_bytes(0, b"123456789"), 0xC59E);
        let zero_to_fifteen: Vec<u8> = (0u8..16).collect();
        assert_eq!(CRC16_MAJOR_SYNC.update_bytes(0, &zero_to_fifteen), 0x704A);

        // and the same three under the polynomial one bit away, so that the
        // assertions above are known to be about 0x002D and not about anything
        // a CRC-16 would give
        let nearby = Crc16::new(0x002F);
        assert_ne!(nearby.update_bytes(0, b"123456789"), 0xC59E);
        assert_ne!(nearby.update_bytes(0, &zero_to_fifteen), 0x704A);
    }

    /// The registers eight bytes at a step are the registers a byte at a
    /// time: for both widths, the polynomials of the streams and two others
    /// each, every length up to four steps and a byte, and seven values the
    /// register starts from.
    #[test]
    fn eight_bytes_at_a_step_is_a_byte_at_a_time() {
        for poly in [0x1Du8, 0x63, 0x07, 0xFF] {
            let crc = Crc8::new(poly);
            for len in 0..=33 {
                let bytes = noise(u32::from(poly) * 131 + len as u32, len);
                for init in [0u8, 1, 0x80, 0xA2, 0xFF] {
                    let slow = bytes.iter().fold(init, |r, &b| crc.update_byte(r, b));
                    assert_eq!(
                        crc.update_bytes(init, &bytes),
                        slow,
                        "{poly:#04x}, {len} bytes"
                    );
                }
            }
        }
        for poly in [0x002Du16, 0x8005, 0x1021, 0xFFFF] {
            let crc = Crc16::new(poly);
            for len in 0..=33 {
                let bytes = noise(u32::from(poly) * 131 + len as u32, len);
                for init in [0u16, 1, 0x8000, 0x00FF, 0xFF00, 0xB752, 0xFFFF] {
                    let slow = bytes.iter().fold(init, |r, &b| crc.update_byte(r, b));
                    assert_eq!(
                        crc.update_bytes(init, &bytes),
                        slow,
                        "{poly:#06x}, {len} bytes"
                    );
                }
            }
        }
        // the lengths at which bytes are taken in lanes and those round them,
        // for polynomials that come round (the first three) and others
        for poly in [0x1Du8, 0x63, 0xF9, 0x01, 0x05, 0x07, 0x2F, 0x62] {
            let crc = Crc8::new(poly);
            let bytes = noise(u32::from(poly) + 5, 300);
            for init in [0u8, 1, 0x80, 0xA2] {
                let mut slow = init;
                for (len, &b) in bytes.iter().enumerate() {
                    let fast = crc.update_bytes(init, &bytes[..len]);
                    assert_eq!(fast, slow, "{poly:#04x}, {len} bytes");
                    slow = crc.update_byte(slow, b);
                }
            }
        }
        // and a megabyte, where a step that loses a byte once in a while shows
        let bytes = noise(7, 1 << 20);
        let slow8 = bytes
            .iter()
            .fold(0xA2u8, |r, &b| CRC8_SUBSTREAM.update_byte(r, b));
        assert_eq!(CRC8_SUBSTREAM.update_bytes(0xA2, &bytes), slow8);
        let slow16 = bytes
            .iter()
            .fold(0u16, |r, &b| CRC16_MAJOR_SYNC.update_byte(r, b));
        assert_eq!(CRC16_MAJOR_SYNC.update_bytes(0, &bytes), slow16);
    }

    /// Both polynomials of the bitstream come round, and one whose powers of
    /// x are not 1 again after 255 bits is not taken in lanes, though it be 1
    /// after 255 bytes, as 0x01 is.
    #[test]
    fn only_a_register_that_comes_round_is_taken_in_lanes() {
        const { assert!(CRC8_RESTART.comes_round && CRC8_SUBSTREAM.comes_round) };
        for poly in 0..=255u8 {
            let crc = Crc8::new(poly);
            let back = (0..=255u8).all(|r| crc.update_bits(r, &[0; 32], 0, 255) == r);
            assert_eq!(crc.comes_round, back, "{poly:#04x}");
        }
        assert!(!Crc8::new(0x01).comes_round && !Crc8::new(0x62).comes_round);
    }

    /// The byte at a time the test above goes by is the bit at a time, for
    /// every byte and every register of both widths: a table of a step that
    /// was wrong in the same way as the byte table would pass the test above
    /// and not this one.
    #[test]
    fn a_byte_at_a_time_is_a_bit_at_a_time_for_every_byte_and_register() {
        for poly in [0x1Du8, 0x63] {
            let crc = Crc8::new(poly);
            for init in 0..=255u8 {
                for byte in [0u8, 1, 0x80, 0x5A, 0xFF] {
                    let mut slow = init;
                    for i in 0..8 {
                        slow = crc.step_bit(slow, (byte >> (7 - i)) & 1 != 0);
                    }
                    assert_eq!(crc.update_byte(init, byte), slow);
                }
            }
        }
        for poly in [0x002Du16, 0x8005] {
            let crc = Crc16::new(poly);
            for init in (0..=u16::MAX).step_by(257) {
                for byte in [0u8, 1, 0x80, 0x5A, 0xFF] {
                    let mut slow = init;
                    for i in 0..8 {
                        slow = crc.step_bit(slow, (byte >> (7 - i)) & 1 != 0);
                    }
                    assert_eq!(crc.update_byte(init, byte), slow);
                }
            }
        }
    }

    /// Textbook (xor-then-shift) CRC-8, as computed by a generic library.
    fn textbook_crc8(poly: u8, init: u8, bytes: &[u8]) -> u8 {
        let mut crc = init;
        for &b in bytes {
            crc ^= b;
            for _ in 0..8 {
                let msb = crc & 0x80 != 0;
                crc <<= 1;
                if msb {
                    crc ^= poly;
                }
            }
        }
        crc
    }

    #[test]
    fn bit_update_matches_byte_update_on_aligned_ranges() {
        let data = noise(1, 64);
        for len in [0usize, 1, 7, 8, 9, 40, 64] {
            let a = CRC8_SUBSTREAM.update_bytes(0xA2, &data[..len]);
            let b = CRC8_SUBSTREAM.update_bits(0xA2, &data, 0, len * 8);
            assert_eq!(a, b, "len {len}");
            let a16 = CRC16_MAJOR_SYNC.update_bytes(0, &data[..len]);
            let b16 = CRC16_MAJOR_SYNC.update_bits(0, &data, 0, len * 8);
            assert_eq!(a16, b16, "len {len}");
        }
    }

    #[test]
    fn substream_crc_equals_the_textbook_formulation() {
        // The other public decoder computes a textbook CRC with initial value 0x3C
        // over all bytes but the last and XORs the last byte in raw. Feeding every
        // byte through the shift-then-xor register with initial value 0xA2 must give
        // the same result: 0x3C is 0xA2 shifted through eight steps.
        assert_eq!(Crc8::shift_only(0x63, 0xA2, 8), 0x3C);
        for seed in 1..40u32 {
            let data = noise(seed, 3 + seed as usize);
            let (body, last) = data.split_at(data.len() - 1);
            let reference = textbook_crc8(0x63, 0x3C, body) ^ last[0];
            assert_eq!(
                CRC8_SUBSTREAM.update_bytes(CRC8_SUBSTREAM_INIT, &data),
                reference
            );
        }
    }

    /// Port of the restart-header checksum used by the other public decoder: the
    /// first byte enters with its two flag bits masked, whole bytes follow, the last
    /// full byte is XORed raw and the remaining bits are shifted in one by one.
    fn reference_restart_checksum(buf: &[u8], bit_size: usize) -> u8 {
        let num_bytes = (bit_size + 2) / 8;
        let mut crc = textbook_crc8(0x1D, buf[0] & 0xC0, &buf[..num_bytes - 1]);
        crc ^= buf[num_bytes - 1];
        for i in 0..((bit_size + 2) & 7) {
            let msb = crc & 0x80 != 0;
            crc <<= 1;
            if msb {
                crc ^= 0x1D;
            }
            crc ^= (buf[num_bytes] >> (7 - i)) & 1;
        }
        crc
    }

    #[test]
    fn restart_crc_over_a_bit_range_matches_the_reference() {
        for seed in 1..40u32 {
            let data = noise(seed, 32);
            for bit_size in [70usize, 88, 93, 100, 121] {
                let reference = reference_restart_checksum(&data, bit_size);
                let ours = CRC8_RESTART.update_bits(0, &data, 2, bit_size);
                assert_eq!(ours, reference, "seed {seed} bits {bit_size}");
            }
        }
    }

    #[test]
    fn crc16_table_update_equals_eight_bit_steps() {
        for byte in [0u8, 1, 0x80, 0xFF, 0x5A] {
            for init in [0u16, 1, 0x8000, 0xBEEF] {
                let mut crc = init;
                for i in 0..8 {
                    crc = CRC16_MAJOR_SYNC.step_bit(crc, (byte >> (7 - i)) & 1 != 0);
                }
                assert_eq!(crc, CRC16_MAJOR_SYNC.update_byte(init, byte));
            }
        }
    }

    #[test]
    fn crc8_table_update_equals_eight_bit_steps() {
        for byte in [0u8, 1, 0x80, 0xFF, 0x5A] {
            for init in [0u8, 1, 0x80, 0xA2] {
                let mut crc = init;
                for i in 0..8 {
                    crc = CRC8_RESTART.step_bit(crc, (byte >> (7 - i)) & 1 != 0);
                }
                assert_eq!(crc, CRC8_RESTART.update_byte(init, byte));
            }
        }
    }
}

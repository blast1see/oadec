# Inputs a fuzzer found

Inputs that broke a target of this crate under libFuzzer, kept under the name
of the target and put to it again by `tests/seeded.rs` with every `cargo
test`. A run of the `fuzz` workflow that finds something leaves its input as
an artifact of the run; once what it found is put right, the input goes here,
cut to what it takes to show it. Each is a few access units or syncframes of a
fixture of this repository with some of its bytes changed, and holds nothing
that is not already in `crates/oadec-cli/tests/fixtures`.

| Target | File | Bytes | SHA-256 | What it is |
|---|---|---:|---|---|
| `truehd_unit_repaired` | `restart-crc-in-the-trailer.bin` | 852 | `c0b2e5cba89bb346b4406d6a30053c981f98bc1406c83f02e9d5987440c20919` | the first access unit of `authored-scene.mlp` with the end pointer of its first substream set to nine words. The restart header of that segment then runs into the two bytes that close it, and its CRC sits in bits the trailer is written over. A repair wrote both, the second over the first, and so a second repair still found one restart CRC and one trailer to change |
| `truehd_unit_repaired` | `trailer-spells-terminator.bin` | 2 002 | `c278aae1401981dd3267c0e79198b9a23679ca1fbb12a3ce22b655c5da1354df` | the segment trailer at offset 116 became the start of a termination word. A second repair found the trailer four bytes later |
| `verdict_parity` | `core-only-a-core-of-fewer-channels.bin` | 7 162 | `74c6f92b05285d0fa4d6617c7b7e0f7e0993502478d4e5f8da5b8ff6b9dbb65b` | round 80 555 of the seeded run, `OADEC_FUZZ_SEED=0`: the first four frames of `authored-scene.ec3` with the third changed and six bytes short. The CRC the target's repair writes at the end of the third frame lands on the header of the fourth, which then says 32 kHz, two blocks and `acmod 4` with LFE, so its core has four channels where the first had six. The decode of the core alone took its channel order from the first frame and reached past the fourth core's channels (round 7: `--core-only` keeps the first core's channels, as the programme keeps the first group's) |

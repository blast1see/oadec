# OAMD payloads a Dolby encoder wrote

Every distinct `object_audio_metadata_payload()` (EMDF / Evolution payload id
11) of three fixtures already in the repository, cut out byte for byte through
the public APIs of `oadec-eac3`, `oadec-truehd` and `oadec-emdf`
(`container::joined`, `candidates`, `parse_evolution`). Nothing here comes from
a title: the streams are encodes of the synthetic scene and the tone scene
whose READMEs give their provenance.

| Files | Payloads | Bytes each | Cut from | SHA-256 of the stream |
|---|---:|---:|---|---|
| `joc512-000.bin` | 1 distinct of 24 | 67 | `crates/oadec-eac3/tests/fixtures/joc-512-tones.ec3` (DEE 5.7.2, E-AC-3 JOC) | `250c8102e6b008f7062903e887f765be4082b174a3996f0974a3d49792375500` |
| `scene-ec3-000.bin` to `-014.bin` | 15 distinct of 63 | 67 | `crates/oadec-cli/tests/fixtures/authored-scene.ec3` (DEE 5.2.1, E-AC-3 JOC) | `c4481f2599328b3c21c98b9f8390bca7ec448077937bf41f74f834ce89f9efe8` |
| `scene-mlp-000.bin` to `-034.bin` | 35 distinct of 63 | 50 (one 51) | `crates/oadec-cli/tests/fixtures/authored-scene.mlp` (DEE 5.2.1, TrueHD Atmos) | `d782d604093578e8c73a190e37ef7a6f7a4b5b7421cfaa274f9bfd406b026061` |

Each file is the payload as its container sized it, trailing bytes included.
`crates/oadec-emdf/tests/roundtrip_oamd.rs` parses each one, turns the parse
back into the model of `oadec_synth::oamd` and writes it again: the bytes have
to come back the same. These payloads take only the paths a Dolby encoder
took for these two scenes; what they do not take has no anchor here.

# Seeds for the `oamd_parse` fuzz target

`/fuzz/corpus/` is ignored by git and its seeds are cut at every run; these
files are what that cut is meant to take for OAMD, together with the 51
Dolby-written payloads under `../oamd_anchor/`.

| Files | Count | What they are | Held to their source by |
|---|---:|---|---|
| `vector-*.bin` | 19 | the known-answer payloads of `oadec_synth::oamd::vectors::VECTORS`, worked out by hand from ETSI TS 103 420 V1.2.1 clause 5.5 (`v3a`, `v4a` in the array order round 6 did not keep) | `seed_files_hold_their_sources` |
| `reserved-*.bin` | 41 | one payload per reserved code or reserved id, written by `oadec_synth::oamd` (the cases of `reserved_code_census`) | `seed_files_hold_their_sources` |
| `../oamd_anchor/*.bin` | 51 | OAMD payloads cut from the Dolby-encoded fixtures | `dolby_anchor_*` |

Both tests are in `crates/oadec-emdf/tests/roundtrip_oamd.rs`. Running it
with `OADEC_WRITE_OAMD_SEEDS=1` writes the first two kinds again from their
sources; without it the test only checks that the files on disk are theirs.
None of these payloads is a Dolby writing except the anchor files, and none
is given to a Dolby tool.

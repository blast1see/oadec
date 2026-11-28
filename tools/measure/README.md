# tools/measure — version-locked measurements against Dolby's tools

oadec's claims against Dolby's decoders and encoders are only as good as the
record of which Dolby build answered. This package makes that record part of
every measurement and refuses to run without it.

- **Black box only.** The Dolby tools are run as installed, unmodified. Nothing
  here inspects, patches or works around them; a tool that will not run is a
  result (`unmeasurable`), not a problem to get around.
- **Independent of oadec's code.** Nothing imports an oadec crate. oadec is one
  more locked binary (`oadec_path` for the release on PATH, `oadec_b0` for the
  round's base build), named by SHA-256 like the Dolby tools.
- **Standard library only.** The analysis steps of stop 2 may use numpy; the
  runner, the lock and the schema check do not.

## Files

| File | What |
|---|---|
| `measure.py` | the runner: `lock-init`, `lock-verify`, `capture`, `manifest`, `validate`, `selftest` |
| `lock.py` | the oracle lock: every `.exe`/`.dll` of a tool with size and SHA-256 |
| `scrub.py` | replaces installation roots by tokens (`<DME_DEE>`, `<DRP>`, ...) and finds anything that still names the machine |
| `minischema.py` | the subset of JSON Schema 2020-12 the manifest schema uses; refuses keywords it does not check |
| `oracles.lock.example.json` | the lock template: tools, include globs, executables; no roots, no hashes |
| `scenarios.json` | the stop-2 measurements M1-M4 with thresholds written before they ran |
| `test_measure.py` | self-tests; need no Dolby tool |
| `../../docs/schemas/measurement-manifest.schema.json` | what a committed manifest must look like |

## Local lock and repository evidence

| | Local (never committed) | In the repository |
|---|---|---|
| Lock | `oracles.local.json`: absolute roots, every file's SHA-256, machine description | `oracles.lock.example.json` (template) |
| Evidence | raw tool output, decodes, encodes, full command lines, logs | manifests under `docs/audit/evidence/round-6-2026-11/`: tool name + version string + SHA-256, input/output SHA-256, numbers, verdict |

A manifest never carries a path, a user name or authorisation data of a tool:
`manifest` and `validate` refuse it (exit 4). `.gitignore` keeps
`*.local.json` out.

## Use

```
python tools/measure/measure.py lock-init --template tools/measure/oracles.lock.example.json \
    --root dme_dee=<Media Encoder>/resources/dee-dir --root drp=<Reference Player> \
    --root dee521=<standalone DEE> --root ffmpeg=<dir> --root truehdd=<dir> \
    --root oadec_path=<dir> --root oadec_b0=<dir> --root python_numpy=<venv Scripts> \
    --out <work>/oracles.local.json
python tools/measure/measure.py lock-verify --lock <work>/oracles.local.json
python tools/measure/measure.py capture --lock <work>/oracles.local.json --exe dee_dthd_encoder \
    --out-dir <work>/m0 -- --help
python tools/measure/measure.py manifest --lock <work>/oracles.local.json --records <work>/m0 \
    --spec <work>/m0-spec.json --out docs/audit/evidence/round-6-2026-11/m0-tool-identity.json
python tools/measure/measure.py validate docs/audit/evidence/round-6-2026-11/*.json
python tools/measure/measure.py selftest
```

On the development machine every call that starts a Dolby tool goes through
the round's job lock, one at a time.

`capture` verifies the tool's lock first and runs the tool with stdin closed and
a timeout (60 s); on a timeout it kills the process tree and exits 5. It
accepts identity calls only: `--help`, `--version`, `--morehelp <topic>`,
`gst-inspect-1.0 <dlb element>`.

`run` is one call of a measurement of `scenarios.json` (or `S1`, the trial
encode of stop 2): only the executables that measurement's call recipes name,
plus oadec, truehdd, FFmpeg and Python; never an authorisation-file argument;
gst-launch pipelines only from a fixed list of elements. The tool's lock is
verified on every call; the full command goes to a local log
(`run-log.local.jsonl`), the command with its roots as tokens to a
`<tag>.run.json` record for the manifest. The tool's own failure is exit 1.

```
python tools/measure/measure.py run --lock <work>/oracles.local.json --scenario M3.1 --exe gst_launch \
    --out-dir <work>/d2/m3 --tag thd-obj -- filesrc location=<in.mp4> ! qtdemux ! ...
```

Exit codes: 0 done, 2 usage or a refused call, 3 the lock does not hold,
4 the manifest is refused, 5 the tool timed out.

## Verdicts

Every measurement carries one of `reproduced` (within the threshold written in
`scenarios.json` before it ran), `changed` (outside it, with the count of
differences) or `unmeasurable` (with its reason; never a success, never turned
into PASS), and `comparable_to_legacy`: `yes` when a stored result of the old
tools exists for the same input, `no` when the new tools only set a baseline.

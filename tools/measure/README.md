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
| `measure.py` | the runner: `lock-init`, `lock-verify`, `capture`, `run`, `manifest`, `validate`, `check-scenarios`, `selftest` |
| `lock.py` | the oracle lock: every `.exe`/`.dll` of a tool with size and SHA-256 |
| `scrub.py` | replaces installation roots by tokens (`<DME_DEE>`, `<DRP>`, ...) and finds anything that still names the machine |
| `minischema.py` | the subset of JSON Schema 2020-12 the manifest schema uses; refuses keywords it does not check |
| `oracles.lock.example.json` | the lock template: tools, include globs, executables; no roots, no hashes |
| `scenarios.json` | the measurements of rounds 6-8 (M1-M9) with thresholds written before they ran |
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
    --root ffmpeg=<dir> --root truehdd=<dir> --root truehdd_b7503a0=<dir> --root truehdd_5923aaf=<dir> \
    --root oadec_path=<dir> --root oadec_b0=<dir> --root python_numpy=<venv Scripts> --root joc_tap=<dir> \
    --continuity <the round's previous oracles.local.json> --out <work>/oracles.local.json
python tools/measure/measure.py lock-verify --lock <work>/oracles.local.json
python tools/measure/measure.py capture --lock <work>/oracles.local.json --exe dee_dthd_encoder \
    --out-dir <work>/m0 -- --help
python tools/measure/measure.py manifest --lock <work>/oracles.local.json --records <work>/m0 \
    --spec <work>/m0-spec.json --out docs/audit/evidence/round-6-2026-11/m0-tool-identity.json
python tools/measure/measure.py validate docs/audit/evidence/round-6-2026-11/*.json
python tools/measure/measure.py check-scenarios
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

## Round 7

- **Signature gate.** A tool's template entry names `require_signature` (the
  certificate subject CN, compared exactly) or `null`. `lock-init` reads every
  file's Authenticode state (`Get-AuthenticodeSignature`, which runs no tool;
  `--signature-file` for states read elsewhere) and refuses (exit 3) a file
  not `Valid` under its signer, but for the files `signature_unsigned_by_continuity`
  names: those may be unsigned or signed by another maker and must carry the
  SHA-256 of the round 6 lock (`--continuity`). The Reference Player 4.3 signs
  only `drp.exe` and `drpv.exe`; its decoder libraries, GStreamer and plugins
  are unsigned, its Qt files signed by Qt. A signed lock has its states read
  again on every check. A manifest naming a Dolby tool that is not `Valid`
  (outside continuity) is refused (exit 4). Locks and manifests from before
  round 7 read as `not_recorded`.
- **Where the signature cannot be read.** On a platform without Authenticode
  (Linux CI) every state is `unsupported` and the lock is made with SHA-256
  alone. Such a lock is enough for oadec, FFmpeg, truehdd and Python, not for
  a Dolby oracle: `run` and `capture` refuse to start a tool whose template
  names `require_signature` under an `unsupported` lock (exit 3). Dolby
  measurements run only on Windows, where the signature is read.
- **No execution policy is touched.** The reader passes its script to
  `powershell -NoProfile -NonInteractive -EncodedCommand` (stdin closed); no
  script file runs and the execution policy is not changed in any scope.
- **Not in the template:** DEE 5.2.1 (unsigned; no oracle of round 7).
- **The decoder's log.** `run --gst-debug dlb<name>:<0-9>[,...]` (gst_launch
  only, Dolby plug-in categories only, else exit 2 before any call) passes
  `--gst-debug=SPEC --gst-debug-no-color` ahead of the checked pipeline and
  records `gst_debug` and the full call in `command_tokenised`; without it the
  record is as before. A `--gst-*` option among the pipeline's own arguments
  stays refused, and no environment variable is read for the log.
- **Oracle families.** `reproduced` across `oracle_version_family` and
  `reference_version_family` needs a `cross_version_threshold` naming both.
- **Scenarios M5-M8**, categorical thresholds, `conditions`, and measurements
  with `threshold: null` (descriptions: only `unmeasurable`). `validate --identity`.

Round 7 fix round (the gates an independent review found weak):
- **A threshold that cannot fail gives no verdict.** An `in` threshold whose
  classes cover a whole class set (`decode`, `hypothesis`, `splice`) takes any
  outcome; such a measurement made no prediction and is `unmeasurable`.
- **Amendments.** A label corrected after the manifest was written keeps its
  old value in the measurement's dated `amendments`; a threshold is never
  amended.
- **Families are required in round 7.** A round 7 `reproduced` (round 7, or
  scenario M5-M8) names `oracle_version_family` and `reference_version_family`;
  `none` says no oracle answered and is refused next to a `<DRP>` or `<DME_DEE>`
  call. Round 6 manifests pass as they were.
- **Where a signature state came from.** Each lock signature record says
  `source`: `authenticode`, `unsupported` or `file` (`--signature-file`); the
  manifest carries it as `signature_source`, and `run` / `capture` records note
  a file. A Dolby tool's state from a file is refused in a manifest: the option
  stays for tests, and the difference shows. A round 7 manifest must carry the
  state of every Dolby tool (`not_recorded` is refused there), a template that
  names signers does not lock a Dolby-labelled tool without one, and the
  product match is "dolby" as a word, in any case, after any leading space.
- **Every spelling of the authorisation-file argument** is refused:
  `-l`, `-L`, `-lx.lic`, `--license=x`, `--LICENCE-FILE`.

## Round 8

- **truehdd at 5923aaf.** A second truehdd build (`truehdd_5923aaf`, token
  `TRUEHDD_R8`, unsigned, a second opinion and no oracle) beside the b7503a0
  build (`TRUEHDD_R7`); like every non-Dolby tool it may run in any scenario.
  Each build has its own token, so neither root is written as the other.
- **A truehdd build is a version family.** Both builds report the same
  version, so a family names a build by its commit, `truehdd-<7 hex>`
  (`truehdd-5923aaf`, `truehdd-b7503a0`): a `reproduced` between two builds
  needs a `cross_version_threshold` naming both. `truehdd-0.6`, as written in
  earlier manifests, is still a family.
- **Class sets of round 8.** Categorical thresholds may also name classes of
  `zero_run` (`a`, `b`, `unresolved`), `clip_gain_start` (`One`, `Own`,
  `unresolved`) and `gate` (`pass`, `fail`); a threshold that takes every class
  of one of them is refused like any other.
- **M9 is round 8.** Its rows are written in `scenarios.json` before they run.
  A round 8 manifest (round `"8"`, or scenario M9, which must say round `"8"`;
  `manifest` writes it so) is held to every rule of round 7: version families on
  a reproduced, the signature state of each Dolby tool, no threshold that takes
  every class. A round 7 measurement taken again in round 8 (M8.7) is filed
  with round `"8"` under its own scenario. Round 6 and 7 manifests validate as
  they did, line for line.
- **References.** `as <id>` in a call recipe names the whole id, letters and
  digits after the dot (`as M9.7b` is M9.7b); an `as` naming no row is refused
  (exit 2) instead of read as no call.
- **`check-scenarios`** checks the M9 rows of the plan (or `--plan`) when they
  are written, before any of them runs: id of its group and once in the plan,
  `comparable_to_legacy`, a threshold in the manifest's shape and dated no later
  than the plan, or `null` with `descriptive_reason`, every `as <id>` naming a
  row, and no categorical threshold that takes every class (exit 4). Earlier
  groups stay as they were written (M6.9 keeps its threshold text).
- **Predicted direction.** A lower bound (`>=`, `>`) on the size of a
  difference (a metric or unit naming a difference, delta, absolute value or
  magnitude, or `|...|`) passes an effect in either direction. The threshold may
  name `predicted_direction` (`of`: the signed difference, `sign`: `positive` or
  `negative`, `rationale`), written with it; an effect of the other sign is then
  rejected. Without it, `validate` and `check-scenarios` warn on a round 8
  threshold (`ok, N warning(s)`, exit code unchanged); it is not an error, since
  a measurement may be two-sided by design. Earlier rounds are not warned.

## Verdicts

Every measurement carries one of `reproduced` (within the threshold written in
`scenarios.json` before it ran), `changed` (outside it, with the count of
differences) or `unmeasurable` (with its reason; never a success, never turned
into PASS), and `comparable_to_legacy`: `yes` when a stored result of the old
tools exists for the same input, `no` when the new tools only set a baseline.

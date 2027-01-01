# Property and snapshot tests

`oadec-bits` uses `proptest` and `insta` as development dependencies only.
The existing production dependency graph is unchanged. These tests need
neither external media nor nightly Rust and run in the existing CI test job.

```sh
cargo test -p oadec-bits --locked
cargo nextest run --workspace --locked
cargo test --workspace --doc --locked
cargo llvm-cov -p oadec-bits --html
cargo insta test -p oadec-bits --check
```

`properties.rs` checks variable-width writer/reader round trips, zero padding,
reads against an independent bit-by-bit reference, and cursor preservation on
peek or failed navigation. Proptest normally generates 256 cases per property;
set `PROPTEST_CASES=4096` in the shell for a longer pass. Keep any generated
`*.proptest-regressions` files in version control to replay minimized failures.

`snapshots.rs` records a manually verified packet layout and the public error
format using inline snapshots. For an intentional contract change, run
`cargo insta test -p oadec-bits`, then `cargo insta review`, and inspect the diff.
Do not automatically accept changed snapshots in CI.

Nextest does not replace the separate documentation-test command above.
Real-media tests remain ignored unless explicitly requested as described in
`CONTRIBUTING.md`. Coverage of `oadec-bits` alone is not whole-project coverage.

# Transcripts

`crates/oadec-cli/tests/transcripts.rs` runs every reporting command (`info`,
`verify`, `verify --decode`, `emdf`, `oamd`, `au`, `rules`) and covers the
sample and object file deliveries. The render has separate tests. For streams
under `tests/fixtures`, the transcript holds the exit code, what was
printed and what was written to `tests/golden/<fixture>.txt`. A report is
recorded twice, as the text a person reads and as the JSON a program does,
because the two are printed by different code. The tests that
assert single fields say that a field is right; the transcripts say that
nothing else moved, which is what a change that only moves code, a new
toolchain or a dependency update has to show.

What differs from run to run is masked: the run time, the speed, the directory
the outputs went to and the tool's own version. Audio that comes out of integer
arithmetic (TrueHD and MLP) is recorded by length and digest. The samples and
the object audio of an E-AC-3 stream come out of floating point and are
recorded by length alone, and so is an ADM file, which names the version of
the tool that wrote it.

```sh
cargo test -p oadec-cli --test transcripts --locked
OADEC_BLESS=1 cargo test -p oadec-cli --test transcripts --locked
```

The second form rewrites the transcripts after a change that is meant to move
a report. Read what `git diff` shows before committing it: the diff is the
change, stated in the tool's own words. A stream added to `tests/fixtures`
needs a line in the test's list, and a transcript no test writes any more is
itself a failure.

The transcripts are taken from the binary cargo built for the test.
`OADEC_TRANSCRIPT_BIN=<path>` names another one, and the test fails if the
path is not a file. The release workflow uses it: after it has packed an
archive it unpacks it again and holds the binary that came out to the
transcripts on `windows-x64`, `linux-x64`, `linux-arm64` and `macos-arm64`
before anything is published.

```sh
OADEC_TRANSCRIPT_BIN=/path/to/unpacked/oadec cargo test -p oadec-cli --test transcripts --locked
```

# The mutation run

`tools/mutants.py` changes one line of the decoder at a time, runs the unit
tests and expects one to fail. Its exit code is the verdict: 0 when every
mutation was applied and caught, but for the ones the tool names as expected to
survive and says why; 1 when one survived that should not have, when an expected
survivor was caught, or when the text a mutation changes is not in its file, or
is there more than once. Each new rule or classifier gets a mutation there.

```sh
python tools/mutants.py --check     # every mutation finds its text, once; CI runs this
python tools/mutants.py --only 'delta allocation'
python tools/mutants.py --out mutants.json
```

# The old and the new binary

`tools/old_new.py` runs two binaries over the same streams and names what
differs: the exit code, every field of the JSON and every line of the text of
the four reports (`info`, `verify`, `emdf`, `oamd`), on stdout and on stderr.
With `--decode-all` it also compares every delivery byte for byte, the PCM of
each presentation, a WAVE file, the DAMF set and the ADM file, and the lines
the decode printed while it wrote them. A field or a line only the new binary
has is listed and not judged; one the old binary had and the new one changed,
dropped or moved is a change. The time a run took and the directory it wrote
to are left out. The summary counts what each command compared, lines, fields
and bytes, because two commands that both said nothing also agree.

The tool is a gate, and a gate is tested like anything else: give it a binary
that is known to print something else and see that it says so
(`docs/audit/evidence/engine-round-2026-11/19-reports-compared.json`).

Two binaries that are both told of a file that is not there agree to the
line. So the tool looks at every stream before its first command and after
its last, and one that was not there either time, or that was another size or
written at another time by the end, is a change of its own: what was compared
was not that stream, and the exit code says so. The summary counts the bytes
of the streams, which is a number the corpus can be held to
(`docs/audit/evidence/engine-round-2026-11/23-a-stream-that-is-gone.json`).

```sh
python tools/old_new.py --old old/oadec --new target/release/oadec \
    --decode-all --tmp <a directory with room> --out old-new.json <streams or directories>
```

# A slower build or slower code

Code that a command never runs can still change its time: it moves the hot loops
behind it across the boundaries the processor fetches by. Two builds of one
source from two paths have read 2.7% apart that way, and in round 18 `verify` read
4% slower on two E-AC-3 streams after a change to the binaural render and one to
the framer; with every function at a multiple of 64 bytes, 0.20.0 and the round
read within 1% of each other there. So `.cargo/config.toml` has every build
place its functions so. The blocks inside them still move. When `tools/bench.py
--compare` shows a difference of that size, compare a second pair in which every
block not fallen into starts at a multiple of 64 bytes too.

Build both revisions in one tree and one target directory, because the path is
part of what moves, and with one compiler, because a revision's own
`rust-toolchain.toml` may name another. In bash, from the repository, with `OLD`
and `NEW` set to the two revisions:

```sh
git worktree add --detach ../oadec-aligned "$OLD"
(
  set -e
  cd ../oadec-aligned
  export RUSTUP_TOOLCHAIN=1.99.1 CARGO_TARGET_DIR=target/aligned
  export RUSTFLAGS="-C llvm-args=-align-all-functions=6 -C llvm-args=-align-all-nofallthru-blocks=6"
  for side in old new; do
    if [ $side = old ]; then git checkout -q --detach "$OLD"; else git checkout -q --detach "$NEW"; fi
    cargo build --release --locked -p oadec-cli
    mkdir -p bin/$side && cp target/aligned/release/oadec* bin/$side/
  done
)
python tools/bench.py --compare ../oadec-aligned/bin/old/oadec ../oadec-aligned/bin/new/oadec \
    --runs 41 --out aligned.json <streams or directories>
```

The 6 is a power of two: 64 bytes. On Windows the binaries are `oadec.exe`. Give
the revisions as commits or tags; `HEAD` would be read in the new tree.

- A difference that stays in the aligned pair is in the code. Look for it there.
- One that goes away or turns round came with the layout, and no line of the change
  will be found to cost it.

That pair answers only that question. It is larger, the precompiled standard
library in it is not aligned, and its times are not the release's, which aligns
the functions and not the blocks. The pair a release is judged by is still the two
default builds.

# Fuzzing

`crates/oadec-fuzz` holds what must be true of the parsers and decoders
whatever bytes they are given, as twenty-two plain functions (twenty-one in `src/targets.rs`,
`verdict_parity` in `src/parity.rs`): the
TrueHD extractor, the access-unit and segment parsers, the TrueHD decoder, the
EMDF container in both its carriages, the OAMD and JOC payloads, and the frame
decoder and the programme decoder of the AC-3 family; and, added since, the
verdicts every command gives of the same bytes (`verdict_parity`), every presentation
decoded in one pass (`truehd_multi`), a stream pushed in pieces
(`stream_push`), the programme decoder under each of its configurations
(`eac3_program_config`), a stream decoded on one thread and on more
(`truehd_threads`), the stages of a pass told the same units however its reads
are cut (`pipeline_push`), records given to a spool and read back
(`spool_merge`), the check of a finished DAMF set and of an ADM BWF file
([`master-check`](master-check.md): `master_damf`, `master_adm`; the first also
reads the set as `compare --metadata` does), the reader
of Matroska tracks, from a file and from a pipe (`mkv_demux`), and that of MP4
tracks (`mp4_demux`). The unit parser, the
TrueHD decoder and the decode on threads are there twice, the second time on
the input with its checksums put right first (below), which is what gets a changed field past
the checksum over it and into the code behind. A function takes bytes
and asserts; one that returns has found nothing. "No panic" is the least of
what they assert. The rest is what two routes to one answer have to agree on:
a stream read whole and the same stream read in pieces, a segment parsed with
and without the place of a failure, two decodes of the same bytes.

The same functions run two ways.

**The seeded run** (`tests/seeded.rs`) is part of `cargo test`. It cuts seeds
out of the committed fixtures (`src/seeds.rs`: runs of access units, frames,
containers, payloads), changes them with a generator that has a seed
(`src/mutate.rs`: a bit, a burst, a field at the edge of its range, bytes lost,
doubled or taken from another input), and hands each result to its target. It
needs neither a nightly toolchain nor a fuzzing runtime, so it runs on every
platform and in the test job of CI. It is blind: nothing tells it which input
reached new code, so it finds what damage in storage finds and not what a
search would.

```sh
cargo test -p oadec-fuzz                                              # 300 rounds a target
OADEC_FUZZ_ITERS=200000 cargo test --release -p oadec-fuzz --test seeded
OADEC_FUZZ_SEED=7 OADEC_FUZZ_ITERS=200000 cargo test --release -p oadec-fuzz --test seeded
cargo run -p oadec-fuzz --example replay -- <target> <file>
```

A failure names the target, the seed and the round, which give the same bytes
on any machine, and leaves the input in a file for `replay`.

**libFuzzer** (`fuzz/`, a workspace of its own with its own lock) wraps each
function in a target and mutates under coverage feedback.

```sh
cargo run -p oadec-fuzz --example corpus -- crates/oadec-cli/tests/fixtures fuzz/corpus
cargo +nightly fuzz run truehd_unit -- -max_total_time=600 -max_len=65536
```

It needs a nightly toolchain and a platform its runtime links on. With the
MSVC toolchain that is the toolset's x64 AddressSanitizer component
(`Microsoft.VisualStudio.Component.VC.ASAN` in the Visual Studio installer),
whose runtime carries the symbols the coverage instrumentation refers to:
without it neither `-s address` nor `-s none` links. With it the targets link,
and one thing more is needed to run them. The sanitizer's runtime is a DLL in
`VC\Tools\MSVC\<version>\bin\Hostx64\x64` of the Visual Studio
installation, and that directory has to be on `PATH`, where a developer prompt
has it. Without it a target ends before it reads an input, with
`STATUS_DLL_NOT_FOUND`, which reads like a crash of the target and is not one
(`docs/audit/evidence/engine-round-2026-11/14-libfuzzer-on-msvc.json`).

The `fuzz` workflow runs every target on Linux each week, by hand, and on a
pull request that touches the targets, and uploads what it finds; `replay`
runs that on any platform. It does not gate other pull requests: a fuzzer
that finds something new says nothing about the change in front of it. What
the last weekly run and the last run of all fourteen targets found, target by
target, is in
`docs/audit/evidence/round-5-2026-11/p0-libfuzzer-runs.json`: no crash in
either, and three of the targets not yet run for the weekly ten minutes. The
two targets added after that record (`pipeline_push`, a stream told to the
stages of a pass however its reads were cut, and `spool_merge`, records given
to a spool and read back) have run in the seeded run and for ninety seconds
each under libFuzzer on Windows, without a finding
(`docs/audit/evidence/round-5-2026-11/integration.json`); the workflow had
not run them when that was written. It has since: all sixteen targets of that time ran
in it on the pull request of round 6 and passed. `oamd_parse` starts there
and anywhere else from 111 payloads kept as files, the hand-worked and
reserved-code payloads of the payload writer and 51 Dolby-written ones, and
ran from them for ninety seconds on Windows without a finding
(`docs/audit/evidence/round-6-2026-11/integration.json`).

What a fuzzer finds becomes a unit test of the code it was found in and, where
it is a rule, a mutation in `tools/mutants.py`. The fuzzers find; the suite
keeps. The input itself is kept too, cut to what it takes, under
`crates/oadec-fuzz/found/<target>/`, and the seeded run puts every one of them
to its target again (`found/README.md` says what each is).

# Putting checksums right

A stream changed on purpose fails at the first checksum over the change, and
what the parser would have made of the change is never seen. A test of a rule
behind a checksum, and a fuzzer that wants to reach the decoder, both need the
checksums recomputed.

`oadec_truehd::Repairer` does that for an access unit: the CRC-16 of a major
sync, the check nibble over the header and the directory, the CRC-8 of every
restart header the blocks reach, the parity and the CRC-8 that close a
segment, and the check nibble and the parity byte of the extra data.
`oadec_eac3::repair::fix_crcs` does it for a syncframe: `crc2`, and `crc1` of
an AC-3 frame, which sits in front of what it covers and is found by running
the register backwards. `oadec repair <stream> -o <out>` applies them to a
whole stream; the command is hidden, because it makes bytes consistent and not
audio right.

Two things are left as they are, on purpose. The lossless check of a restart
header is a statement about the samples: a changed sample is meant to fail
it. And the protection of an EMDF container or an Evolution frame is keyed;
nothing here computes it, and a payload changed under it stays changed under
the protection it had.

On a sound stream a repair changes no byte. That is its test: the fixtures in
`cargo test`, and every stream of the work directory by hand
(`docs/audit/evidence/engine-round-2026-11/09-checksum-repair.json`).

And a repair that has been made leaves nothing for a second one to do,
whatever the stream. That took a rule for the one place where two checksums
claim the same bits: a restart header that runs into the two bytes that close
its segment has its CRC where the trailer is written, and those bytes are the
trailer's. libFuzzer found the unit that showed it. A test now cuts the first
segment of every fixture unit to every length and repairs each twice
(`docs/audit/evidence/engine-round-2026-11/25-a-second-repair.json`).

# The commands as calls

Asking a command about a stream took a process and a file: start `oadec`,
read what it printed, read its exit code. `oadec_engine::api` is the commands
without the command line. Each function does what a command does and hands
back what it found; none prints, and none ends the process. The engine is a
crate of its own, with no command line in it: `oadec-cli` parses arguments,
hands the engine stdout and stderr, and turns a verdict into an exit code.

| The call | The command | What it hands back |
|---|---|---|
| `api::info(&source)` | `info` | the report; `json()` is what `--json` prints |
| `api::verify(&source, &options)` | `verify` | the report, and `clean()`: exit code 0, where anything else is 7 |
| `api::oamd(&source)`, `api::emdf(&source)` | `oamd`, `emdf` | the report and `clean()` |
| `api::decode_pcm(&source, &options, &mut sink, &mut remarks)` | `decode --format pcm`, `wav`, `caf` and `w64` | the samples, in the sink; `findings()?.verdict()` is the exit code |
| `api::decode_objects(&source, base, &options, &mut remarks)` | `decode --format damf` and `adm` | the files, at `base`; `findings()?.verdict()` is the exit code |

A stream is a `Source`: `Source::file(path)`, or `Source::memory(name,
bytes)` for one that never was a file. Samples go into a `PcmSink`.
`PcmFile` is the file the command writes, raw, WAVE (RF64 past 4 GiB), CAF or
Wave64, and
`PcmBytes` keeps them in memory with what the header would have said. The
object outputs are files whoever asks, because a DAMF set and an ADM file are
closed by going back over what was written. What a decode says while it runs
goes to `remarks`, a line at a time: `std::io::stderr()` to hear it as the
command says it, `std::io::sink()` not to.

A failed write takes back the files it made ([`output.md`](output.md), *When
writing fails*). A file it cannot remove is not said by the engine: the
error carries a line for each, `api::not_taken_back(&error)` (of an
`oadec_engine::Error`, of its `cause()`), and the command says them on
standard error before the line of the error. A
`PcmFile` of the caller's own hands its lines over with `given_up()`; one
dropped with lines nobody took says them on standard error, as an object
output dropped unfinished does.

```rust
use oadec_engine::api::{self, PcmBytes, PcmOptions, Source, VerifyOptions};

let source = Source::memory("changed.thd", bytes);
let clean = api::verify(&source, &VerifyOptions::default())?.clean();
let mut samples = PcmBytes::default();
let verdict = api::decode_pcm(&source, &PcmOptions::default(), &mut samples, &mut std::io::sink())?
    .findings()?
    .verdict();
```

What the command line refuses of an option that does not apply
([`exit-codes.md`](exit-codes.md#an-option-that-does-not-apply) has the
list), the call that takes the option refuses in the same words: a start, a
presentation or kept duplicates for an AC-3 stream, the options of the AC-3
decoder and the readings of the JOC matrices for a TrueHD one, the options of
one object format for the other. The command line refuses an option that was
given; a call can tell one only by its value, and refuses it away from its
default.

The engine does not print its reports, and does not name stdout or stderr for
them. The one exception is an output dropped before it was finished: what it left
behind, if nobody took those lines, goes to standard error (above). The
values a call hands back have methods that write what the command says
(`print`, `print_summary`) to the writers they are handed:
`report.print(json, &mut out, &mut err)` writes to `out` what the command
prints on stdout and to `err` what it says on stderr, so the text of a report
can be had in a buffer, in a file or not at all. The command line is the
calls, or the functions under them, and those methods with its own two
streams, one after the other, which is what keeps the two from drifting
apart. A write that fails ends the call with its error.

A walk over a stream draws nothing either. A source can be given a watcher
(`Source::watched`), which is told of every walk over it: what the walk is
doing, how many bytes there are and, unit by unit, where it is. The command
line's watcher is the line it draws on a terminal; a source without one is
walked in silence.

`tests/api.rs` holds every call to its command, on every fixture and for a
file and for the same bytes in memory: the report field for field, the
verdict against the exit code, every delivery byte for byte, each refusal
word for word. That nothing is printed is tested the only way it can be,
from outside: the test runs itself again as a process of its own, makes
every call there, on the fixtures and on copies of them with bytes changed
and with their second half cut off, and reads what that process wrote.

Which functions print is not left to the reader. The crate denies clippy's
`print_stdout` and `print_stderr`, and a function that prints carries an
`allow` that says so; the lint run in CI lets no other through.

# One set of calls, whatever the stream

`api` hands back, family by family, the report a command prints, and refuses
in the words the command says. That is what holds the command line and the
calls together, and it is not what a caller wants who is no command line: to
ask a stream what it is without knowing its family first, to read one report
of the checks whichever family it is of, and to tell a file that is not there
from a stream that cannot be decoded. The calls at the root of
`oadec_engine` are that, and each stands on the call of `api` beside it.

| The call | What it hands back |
|---|---|
| `probe(&source)` | a `Probe`: the `format` of the stream (`TrueHd`, `Mlp`, `Ac3` or `Eac3`, by what the stream holds and not by what its file is called) and what `info` reports |
| `verify(&source, &options)` | a `VerifyReport`, the same fields whichever family: `format`, `clean`, `first_problem`, `tally` (the findings by severity and by rule), `coverage`, `regions`, `census`, `protection`, the whole report as `verify --json` prints it (`info`) and the report of the family (`report`) |
| `decode(&source, &options, &mut sink, &mut remarks)` | the samples, in the sink |
| `decode_objects(&source, base, &options, &mut remarks)` | the object programme, in the files at `base` |
| `metadata(&source)` | a `Metadata`: what `oamd` reports (`objects`) and what `emdf` reports (`containers`) |

The format is what the first sync of the stream says: of a TrueHD or an MLP
stream the sync word of its first major sync, whether or not the major sync
could be read past the word, and of an AC-3 family stream the syntax of the
first frame that decodes.

Three fields of a `VerifyReport` are not in the same place in the two
reports, or not in both, and the call reads each where it is. `protection`
is what the protection fields of the containers say, counted without a key:
in the extra data of a TrueHD stream and in the skip fields of an AC-3
family one, and of a stream without a container it says there are none.
`regions` are the stretches of a TrueHD stream that damage reaches; the
findings of an AC-3 family stream each name their frame, and it has none.
`census` is there when it was asked for, which it can be of a TrueHD stream
alone.

What a call could not do is an `Error` of one of four kinds:

| The kind | When |
|---|---|
| `Io` | the source could not be opened or read, or an output could not be written |
| `NoStream` | the source holds no stream the engine reads |
| `Refused` | something was asked for that does not apply: an option of the other family, or of the other object format |
| `Stream` | the stream could not be reported or delivered as asked: a stream none of whose frames decodes, a decode that could not go on, a programme the output cannot carry |

An `Error` is written as the command line writes it after `error: `: the
whole of what went wrong, with everything that led to it, in one line. So it
names no source, and whoever writes an error and then its sources writes
this one once. `cause()` hands back what the line is written from, for a
caller that wants what lies at the bottom of it, the `io::Error` of a file
that is not there for one.

```rust
use oadec_engine::api::{Source, VerifyOptions};
use oadec_engine::Error;

let source = Source::file(path);
match oadec_engine::verify(&source, &VerifyOptions::default()) {
    Ok(report) if report.clean => println!("{}: clean", report.format),
    Ok(report) => println!(
        "{}: {} errors, first: {:?}",
        report.format, report.tally.error, report.first_problem
    ),
    Err(Error::NoStream(_)) => println!("not a stream"),
    Err(e) => return Err(e.into()),
}
```

The kinds are found by what marks an error where it arises, a refusal and a
source without a stream each by a type of its own, and where nothing marks
it by whether reading or writing is what failed. The command line says what
it said and ends with exit code 2 for all four, as it did.

One stream is said differently by a call and by a command. Of frames none of
which decodes, a stream of dependent substreams alone for one, `info` and
`verify` have no report to print and say `no decodable frames` in a line;
`probe` and `verify` have no report to hand back either, and hand back that
line as an `Error::Stream`. `metadata` still reports such a stream, as not
clean, and `decode` delivers nothing of it and calls that faulty.

`tests/calls.rs` of the engine holds each call to the call of `api` it
stands on, over every fixture, every stream the campaign turned up, an AC-3
stream a recipe writes and the stream of dependent substreams, and each kind
of error to a case of it.

# One verdict on the same bytes

Every command that delivers audio or metadata is to decide between clean and
faulty with the list of faults `verify` uses
([`exit-codes.md`](exit-codes.md)). That sentence has been false more than
once, each time in a stream nobody had put to two commands, and each time it
was found by accident. `oadec_fuzz::parity` puts it to the test on purpose: a
stream goes to every command that reads one, through the calls above, and
`check` holds what they said to the policy, clause by clause:

- what holds no stream holds none for any command: the reports refuse it
  together, and nothing is delivered from it;
- a fault `verify` finds is a fault to `verify --decode`, to `emdf` and
  `oamd`, and to every delivery, which is faulty or was not made. What
  the policy keeps out of the verdict of a delivery is the exception, for a
  delivery alone;
- a fault of a delivery is one `verify --decode` finds;
- `--decode` adds to `verify` what a decode shows and nothing else;
- a declared loss is of the object outputs alone.

It runs three ways, like every target of the crate. `verdict_parity` is a
target among the others, with a libFuzzer wrapper and a place in the weekly
run. `tests/campaign.rs` is the seeded campaign: seeded changes to runs of
the fixtures and to the streams `oadec-synth` writes, three in four with
their checksums put right so that the parsers behind them see the change,
each put to every command, the object outputs among them. A stream that
breaks a clause is left in a file, to be replayed, and any round can be made
again from its numbers and looked at:

```sh
cargo test -p oadec-fuzz --test campaign --locked            # 3 000 rounds, with every cargo test
OADEC_CAMPAIGN_ITERS=200000 cargo test --release -p oadec-fuzz --test campaign -- --nocapture
cargo run -p oadec-fuzz --example replay -- verdict_parity <file>
cargo run -p oadec-fuzz --example round -- crates/oadec-cli/tests/fixtures <seed> <round> [file]
```

The campaign also counts what it does not claim: how often each set of
answers came, and how often a changed stream went through every command
without a word and decoded to other samples. With the checksums put right
that is most changes to a short run, because the lossless check of a restart
interval is in the restart header after it and the end of a stream has none.
It is why the campaign puts the checksums right, and it is not detection.

A campaign can only say what it happened on. `examples/flips.rs` goes through
all of what is one bit away from the streams the campaign starts from: every
bit of every one of them is changed in turn, the checksums are put right,
every command is asked and the answers are held to the same clauses. That is
two million streams and half an hour of every core of a workstation, so it
is a tool and not a test:

```sh
cargo run --release -p oadec-fuzz --example flips -- crates/oadec-cli/tests/fixtures tally.json [directory]
```

Its tally is where a thing the policy allows and a random change seldom
makes gets counted. A metadata report that finds a fault in a stream `verify`
calls clean did not come up once in the rounds of the campaign; a few bits in
ten thousand of a stream that carries objects make one, and with a directory
the first stream of each such kind is written there.

`crates/oadec-cli/tests/found` keeps the streams these turned up, with a test
that holds every command to what it says of each: two that the commands told
two stories of, and five that show what the policy lets one command say and
another not.

# Streams written from a recipe

`crates/oadec-synth` writes TrueHD and MLP streams from recipes: a layout, a
plan that says what codes each block, and the samples. It is there for the
syntax no encoder on hand will write, and for anything that has to be decoded
to samples that are known beforehand (`docs/truehd.md`, *Streams written from
a recipe*).

```sh
cargo run -p oadec-synth -- list                              # the recipes, and what each carries
cargo run -p oadec-synth -- write fir-orders a.thd a.pcm      # one stream, and its samples as 24-bit PCM
cargo run -p oadec-synth -- write eight-channels.p1 a.thd a.pcm  # the same of a presentation under the widest
cargo run -p oadec-synth -- all <directory>                   # every recipe
cargo test -p oadec-synth                                     # the writer, the recipes, the record
```

A stream of several substreams has a presentation for each. The name of the
recipe is the widest, whose samples the stream was written from;
`<name>.p<index>` is the presentation of the substream at that index under
it, whose samples are what the writer worked out its matrices come to. `all`
writes a `.pcm` for each, and `digests` a line.

The writer shares no code with the decoder, and that is not enough to make a
stream a reference: both were written by one hand from one reading of the
format. The reference is what outside decoders make of the stream.

```sh
cargo build --release -p oadec-synth -p oadec-cli
python tools/synth_accept.py --out <directory>                # FFmpeg, truehdd and Dolby's decoder on every recipe
python tools/synth_accept.py --out <directory> --record       # and rewrite crates/oadec-synth/specs/digests.tsv
```

`synth_accept.py` runs FFmpeg, `truehdd` and, where the Dolby Reference
Player is installed, Dolby's decoder on each stream and compares what they
write with the samples of the recipe, byte for byte. A recipe is confirmed
when two of them give the samples. `--record` writes the digests of every
stream and of its samples with the decoders that gave them, the ones that gave
others and the ones that refused; it writes nothing while a recipe lacks its
two. `cargo test` holds the writer to that file, so a stream cannot change
without having been in front of the decoders again.

Every presentation is asked of every decoder and has its own line: FFmpeg by
`-downmix` where it is not the widest, `truehdd` by `--presentation`, Dolby's
decoder by the `presentation` and `out-ch-config` of its element. A recipe is
confirmed when each of its presentations is. Eight channels are compared in
the order of the stream; FFmpeg and Dolby's decoder write them with the back
pair in front of the side pair, and the tool puts theirs back first.

A new recipe goes into `src/recipe.rs` with the tools a census of it has to
name, and into the record by a run with `--record`; the two are committed
together. A recipe on which the decoders disagree is still a recipe while
two of them give its samples, and the disagreement is in the record:
`filter-at-restart` and `output-shift-down` are there because FFmpeg reads
them otherwise than `truehdd` and Dolby's decoder do. Recording needs the
Dolby Reference Player: for those and a few others it is one of the two, and
without it the tool writes nothing.

The crate has a second list, `PROBES`: streams that go past a bound of the
format or into a field whose meaning is not public (`docs/truehd.md`,
*Probes*). `oadec-synth` lists and writes them with the recipes, their names
beginning `probe-`, and `synth_accept.py` puts them in front of the same
decoders and records what each did in `specs/probes.tsv`. A probe needs no
confirmation and gets none: it is a question. The tests hold the record to
the streams, and the commands to what they do with each today.

The crate writes AC-3 frames as well, for delta bit allocation (`docs/eac3.md`,
*Delta bit allocation, on frames written for it*). Their names begin `ac3-`,
and `probe-ac3-` for the probes.

```sh
cargo run -p oadec-synth -- write ac3-delta a.ac3 a.f32       # the stream, and its samples as 32-bit float
cargo run -p oadec-synth -- ac3-digests                       # every AC-3 stream: digest, rate, frames
cargo test -p oadec-synth --test ac3                          # the writer against the decoder, and the record
```

Nothing about AC-3 is lossless, so `synth_accept.py` judges these by a
signal-to-noise ratio and not by a digest: a decoder has given the samples of
a stream when every channel of what it wrote is within 80 dB of them, at no
delay or at the 32 samples Dolby's decoder adds. Two decoders read AC-3 from
outside, FFmpeg's and Dolby's, and a reference needs both. `--record` writes
`specs/ac3.tsv` with the other two files, a line a stream, references and
probes together; the samples themselves are not in it, because the writer
works them out afresh and the tests compare this decoder's with those.

# Scenes through the encoders and back

Everything above asks whether a decode is right by another decode or by the
bytes. `tools/interop.py` asks what comes back of a programme whose every number
is known, after Dolby's encoders have had it, and asks it across what a programme
can be. It needs the Dolby Media Encoder; the Reference Player and the
Conversion Tool are used where they are installed.

```sh
python tools/interop.py --self-check                       # the design, the scenes and the measures, on known answers
python tools/interop.py plan                               # the 51 rows
python tools/interop.py run --work <dir> --path stream     # every row to E-AC-3 JOC and back; --rows 0-9 for some
python tools/interop.py run --work <dir> --path truehd     # or conversion, own-adm, second
python tools/interop.py probe --work <dir>                 # one object alone and one thing said of it
python tools/interop.py programme --work <dir>             # what a second generation says of the programme, its encoder told or not
python tools/interop.py report <dir>/rows-*.json           # the rows counted, and the paths held to each other
```

A row is one value of each of seven axes, and the rows are a pairwise design:
every value of every axis is with every value of every other in some row. The
scene of a row is written by the hidden command `oadec atmos-author`, whose
scenes can say for this what a master says besides places: `fps`, `warp_mode`,
`snap` and `zones` in a state of an object, a signal for a channel of the bed
(`bed_signals`), and for a tone the sample it begins at and the sample it has
ended by (`from`, `until`), so that the elements of a scene can sound one after
another. A tone that sounds alone is told from every other by when it sounds;
tones that sound together are told apart by pitch alone, and a coder that rebuilds
objects from a downmix band by band does not keep apart what shares a band. Both
kinds of scene are in the design, and the report counts them apart.

What is held to the scene is, for every stretch an object rests at a place, the
power of its tone in every element of the decode, the element with most of it and
its share, where that element says it is, what it says of gain, size, lock and
zone, and when it first says a place the object was told to move to. What is held
to the other decoder is every element, sample by sample, after lining the two up
by where the programme begins: a steady tone lines up with itself every period.
The stream is asked what it says of itself with `info`, `oamd`, `emdf` and
`verify`. What the 269 streams of the first run said is in `docs/dolby-tools.md`,
*A matrix of round trips*, and in
`docs/audit/evidence/engine-round-2026-11/54-scenes-through-the-encoders-and-back.json`.

One thing the run taught about the method. Five TrueHD streams of masters that
differed only in the frame rate they name differed in a few bytes, and that read
as the frame rate's doing until the same master was encoded twice: that encoder's
streams of one master differ as much from run to run. A difference between two
encodes says something of what was changed only beside two encodes of nothing
changed.

# What a stream says of its programme, for the encoder of a second generation

A master has the sound of a programme and where it is, and no field for what a
stream says of the programme as a whole: the dialogue normalisation, the downmix
to two channels it prefers and its levels, the DRC profiles. An encoder that is
given the master of a decode measures the first anew and takes its defaults for
the rest. `tools/encoder_arguments.py` reads what a stream says, with `oadec
info`, `emdf` and `oamd`, and writes it as the arguments Dolby's encoders take.
`--json` has what it read, the arguments for each encoder, what the decode has to
be told (`--warp-mode stream`, the default since round 10), and what is left to the encoder and why.

```sh
python tools/encoder_arguments.py --self-check      # twelve known answers, without a stream
python tools/encoder_arguments.py stream.ec3        # a line of arguments an encoder
python tools/encoder_arguments.py stream.ec3 --json
python tools/interop.py programme --work <dir>      # twelve first streams and two second generations of each
```

Nothing is told of a field the stream says two things of. What the arguments
bring back and what they cost is in `docs/dolby-tools.md`, *The dialogue
normalisation and the downmix are the rest of it*, and in
`docs/audit/evidence/engine-round-2026-11/60-what-a-second-generation-says-of-the-programme.json`.

It was to be a file the decoder writes beside a master. It is a tool beside the
decoder, because the reports had everything such a file would hold once `info`
reported the downmix, and what turns a report into an encoder's options is a
table of one vendor's spellings, which belongs with the tools that run that
vendor's programs.

# Another program's reading of the ADM file

`tools/resolve_import.py` puts files to DaVinci Resolve Studio through its
scripting interface, as a black box: it makes a project of its own, imports each
file, records what the program says of the clip, and deletes the project. With
`--render` each clip is put alone on a track of as many discrete channels as the
program gives the clip, the sound is rendered and read back, and files given
together with `--same` are held against the first of their group sample by
sample.

```sh
python tools/resolve_import.py --self-check
python tools/resolve_import.py plain.wav --out resolve.json --render <dir> \
    --same own-adm.wav <the Conversion Tool's ADM file of our master>/output.wav own-master.atmos \
    --same master.atmos <the Conversion Tool's ADM file of it>/output.wav
```

The program has to be running (`Resolve -nogui` will do), to be the Studio
edition, and to take scripts from the machine. Making a project closes the one
that is open, so it is run on a Resolve started for it.

What the program says of an import is a label. Every master is "Dolby Atmos" and
twelve channels whatever it holds, 53 files of 53 with 7 to 25 channels in them,
so the label says that a file was taken and no more. The render says the rest.
Over eleven programmes, four scenes through both encoders and heads of three film
tracks, the render of the ADM file this decoder writes is the render of the ADM
file Dolby's Conversion Tool writes of the same programme, in every sample of
all twelve channels, and so is the render of this decoder's master. Dolby's own
pair, a master and the Conversion Tool's file of it, renders the same too, which
is the control. A file with its objects moved does not, in four scenes of four:
the comparison can fail.

Three things about the method. The first control that was to fail passed: it had
moved the coordinates of a bed channel, which the program places by its label,
and a control that cannot fail says nothing. The first timeline a project is
given does not render through the interface, and the program does not say so. And
a script can ask for no track with height channels; an "adaptive" track of twelve
takes the program's 7.1.4 rendering as it is. The interface says nothing of the
objects the program read, so their number, places and times are held only through
the sound it makes of them. Measured:
`docs/audit/evidence/engine-round-2026-11/59-what-another-program-reads-of-the-adm-file.json`.

# A library read from end to end

`tools/sweep.py` reads the first minute of every Dolby track of a library, which is
seconds a file, and most of what these documents count over a library is counted over
such heads. A head does not exclude what an encoder does once an hour, and it cannot hold
a seamless branch or a reel change. With `--seconds 0` the sweep reads every track whole,
and `tools/whole_tracks.py` says what the whole tracks hold that their heads do not.

```sh
python tools/sweep.py <library> --out heads --oadec <binary>
python tools/sweep.py <library> --seconds 0 --out whole --tmp <another disk>/cuts \
    --oadec <binary> --low-priority --stop-file whole/stop
python tools/whole_tracks.py --self-check
python tools/whole_tracks.py --whole whole/report.json --heads heads/report.json --out whole.json
```

A whole track is as long as the file it is in, so the tracks of a file are cut in one
reading of it, one output a track, and examined while the next file is read. The library
is read once, at the speed of its disk, and a shelf of remuxes is most of a day. The
report is written file by file: a sweep that is run again goes on after the files its
report has, and a file named with `--stop-file` ends it after the file in hand.
`--low-priority` puts the sweep behind everything else on the machine. On Windows that is
the background mode of a process, which lowers its reading of the disk as well as its
share of the processor and which the processes it starts are in too; the idle priority
class alone leaves the reading of the disk where everybody's is. Under load the sweep all
but stands still, which is what the mode is for; on an idle machine it costs a verify of
a whole track nothing that can be measured. A track that is not clean is kept beside the
report, up to `--keep-gb` in all, so that it can be put to another decoder; past that it
leaves its row, and is cut from its file again when it is looked at.

`tools/whole_tracks.py` holds the rows of the whole tracks against the rows of the heads
of the same tracks: the tracks that are clean for a minute and not for their length;
every rule and every coding tool, with the tracks whose head does not have it; of TrueHD
and MLP tracks the places where the timing jumps, and the counters and values of the
syntax census that are zero in every head and not in every whole track; of AC-3 and
E-AC-3 tracks those that say something of their downmix or of their dialogue level in
part of their frames only, what their metadata containers declare of their protection,
and what changes in the objects of JOC beyond the head. Both sweeps are made with one
binary, or a rule the newer one has is read as something the heads lack. The output is
counts and names no file.

A track that is not clean is a question of whose the fault is: the file's, the
reading's, or this decoder's. Three things answer it. The place this decoder names and a
stretch just before it are put to other decoders, both cut the same way, so that what a
cut at bytes makes a decoder say of its two ends is in the control as well. The file is
cut again at the place and the bytes of the finding are looked for in the new cut: found,
the file holds them and the reading did not make them. And a whole AC-3 track is decoded
by three decoders and held frame by frame, the frames with a finding against all the
others, since a ratio between two decoders is not the same from frame to frame.

Two things make the third harder than it sounds. A decoder may leave a frame out, or
write fewer frames than it was given, and everything it writes after that is early. So
the frames are counted on a decode that writes 1536 samples for every frame, which
FFmpeg's does, and where each of the two others is against it is measured along the whole
track. And the noise a decoder draws for the mantissas that have no bits goes on from
frame to frame. This decoder draws the noise Dolby's draws, and the two stand above
100 dB, but only while both have decoded the same frames: after one frame that one of
them decodes and the other conceals or leaves out, they stand where two decoders with
their own noise stand, 45 to 55 dB, for the rest of the track. A track with such a frame
is read in two stretches, before it and after it.

Of a frame that fails a checksum or would not decode, the two checksums are read again by
a reading that is not this decoder's, and a clip of the frame and the 32 on each side of
it goes to the three decoders: what each wrote at the frame against what it wrote before
it, whether it wrote the frame at all, and whether the two others wrote the same. Of a
track that says something in part of its frames, the first bits of every frame are read
and the runs of frames that say the same are counted: a track of one encoding is one run.

FFmpeg is a second opinion that has to be read with care here. Of a damaged TrueHD access
unit it says nothing at the level of an error, and it ends with 0. It skips every frame up
to the next major sync and says so as a warning, "Stream parameters not seen", once and
then as a count of repeats; the frames it skips are the access units lost. Of an AC-3
frame whose checksum fails it says nothing either, and decodes it, unless it is told to
check (`-err_detect crccheck`), and then it writes something else in its place. And where
two TrueHD encodings are joined it compares the lossless check word across the join and
says it failed, which a decoder that knows a branch for what it is does not do.

One shelf was read this way: 294 files, 1210 tracks, 2702.7 hours whole against the 19.9
hours of their heads, in 22 hours 36 minutes of one disk. 14 tracks are not clean for
their length, and 13 of them are clean for a minute.

- Four TrueHD tracks, all with seamless branches, have 18 damaged stretches, and every one
  ends at a branch. FFmpeg skips at each the frames this decoder loses, 13 to 126 of them,
  truehdd calls each fatal, the stretch before each is clean in all three, and the file
  holds the bytes. The damage is in the files, at their joins.
- One TrueHD track is two encodings end to end. Its timing jumps once, where no seamless
  branch may, the two sides declare another peak rate, and nothing is lost.
- Seven AC-3 tracks have 1472 frames of 1 565 517 whose audio blocks end inside their
  closing bits. With the noise of the two decoders in step, the 251 that can be held
  against Dolby's decoder stand as the frames beside them do: 93.2 dB at the least, where
  the lowest tenth of the others is under 101.6 to 105.5 dB. They decode as Dolby's
  decoder decodes them.
- Ten frames of four AC-3 tracks, two of them among the seven, fail a checksum or would
  not decode, and the files hold the bytes of all ten. The three decoders do three things
  with a frame whose checksum fails: this one and FFmpeg decode what is there, FFmpeg told
  to check and Dolby's decoder write something else, and Dolby's writes three frames fewer
  where the first checksum fails. One frame has both checksums right and a code the
  standard gives no meaning; the two others decode it and this decoder would not, and
  does now, as Dolby's decoder does (`docs/eac3.md`). And this
  decoder left the three frames it would not decode out of what it wrote, 1536 samples
  each, where the two others keep the length of the track: that one was this decoder's
  fault, and a frame of silence stands in the place of such a frame now (`docs/eac3.md`).
- Three clean tracks say something in part of their frames: a downmix in 96 657 of 217 123,
  a second downmix in 2530 of 285 382, a second dialogue normalisation in four frames at
  the end. Each is an encoding joined of pieces, and no head showed it.

What the tracks use beyond their first minute, what the TrueHD syntax census still has
not seen, and the rest of the count are in the evidence:
`docs/audit/evidence/engine-round-2026-11/62-a-library-read-from-end-to-end.json`.

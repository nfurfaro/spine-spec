# Frozen CLI corpus

`cli_golden.jsonl.gz` is the permanent regression test for the `spine` shell. It was recorded from
the Python reference implementation, which has since been removed together with its generator;
`../cli_golden.rs` replays every step through the `spine` binary. Do not regenerate or edit it: a
difference is a behaviour change in the shell. If a change is intended, say so in the changelog and
update the affected cases deliberately.

## How it was generated (version 2)

- Generator: `oracle/diff_cli.py` (SHA-1 `f83dc4d3bd86928aa0936f09a673feea04d0ca48`), which imports
  `oracle/gen_corpus.py` (SHA-1 `c26570866c5fb9100473474bb32809674edc4192`) for its walks. Run with
  CPython 3.14.4 as

      cargo build -p spine-spec
      python3 oracle/diff_cli.py --walks 4 --old-logs 6 --steps 40 \
          --record crates/spine/tests/fixtures/cli_golden.jsonl.gz

  It drove `python3 oracle/spine.py` and the `spine` binary in two temp repos in lockstep, and
  recorded the reference's result for each step.
- Reference: `oracle/spine.py` (SHA-1 `dfaa068aa0ff831ce90dc35b0a416f990ac287c7`) over
  `oracle/spine_core.py` (SHA-1 `e75bf4a5dab4cb718401a353a8e7033f1a1aa275`, the core of parity
  corpus version 2; see `crates/spine-wire/tests/corpus/README.md`). `spine.py` is the original
  shell with one fix: its `--name`, note-target and Rex-id patterns use `re.fullmatch`, so a value
  ending in `"\n"` is invalid (Python's `$` matched before a final newline).
- Contents: 557 ops: 358 `cli` steps, 128 `file` checks, 33 `write`, 23 `user`, 15 `rm`. Sequences:
  a scripted run (every subcommand and its error paths, ledger states, named specs, `server.json`
  states, corrupt logs), 6 old logs from the corpus generator's walks (seeds 0-5, with lapsed
  claims, plus corrupted copies), and 4 live walks (seeds 10000-10003, 40 steps each).
- Normalization: the temp repo path is `<ROOT>`; `YYYY-MM-DDTHH:MM:SS+00:00` timestamps are `<T>`;
  the reference's program name `spine.py serve` reads `spine serve`. Argparse usage errors compare
  the exit code only. `write` ops carry the bytes the reference wrote, including wall-clock
  timestamps, so re-running the generator does not reproduce the file byte for byte.
- gzip with `mtime=0`; `crates/spine-wire/tests/support/gunzip.rs` decompresses it.

## Deliberate differences from the reference

The generator also compared both implementations' results. In the run that recorded this file, 14
results differed, all deliberate:

- 9 CLI steps where the reference let an exception escape (exit 1, e.g. `FileNotFoundError`,
  `JSONDecodeError`, `ValueError` for a malformed `server.json`, `UnicodeDecodeError` for a log with
  invalid UTF-8). spine prints the same kind and message as one JSON line and exits 70. The fixture
  holds the reference's exit 1; `cli_golden.rs` expects 70 for exactly these steps (an exit-1
  error whose kind is not one of spine's four) and asserts how many there are: 9 in version 2,
  3 since version 3 (the six invalid-UTF-8 steps became a corrupt log; see below).
- 5 HTTP requests (the generator's HTTP comparison is not recorded here; `tests/http.rs` and
  `tests/hardening.rs` cover the server): rejected POSTs carry `Connection: close` (request
  smuggling hardening, DESIGN.md).

One later change is also applied by the harness rather than by editing the fixture: `status`
adds a `link` note to a running server's entry (the session key is never printed: a tab gets it
through a one-time link from `serve` or `spine link`; see DESIGN.md). `cli_golden.rs` inserts that note into the recorded `status` output where
a server is shown (re-encoding it losslessly) and asserts this happens for exactly 1 step.

One step is recorded with spine's result rather than the reference's (the generator's `KNOWN`
table): `do --json '{"a": NaN}'`, which Python parsed and spine rejects as invalid JSON
(`serde_json` cannot hold NaN).

## Version 1 → 2

Version 1 recorded the reference's four core bugs and the shell's `$` quirk; the fixed binary
failed 31 of its checks. In version 2, 21 CLI steps and 4 file checks change (and 12 `write` ops,
whose logs carry fresh wall-clock timestamps): a list- or object-typed `type` is `SpineInvalid`
(exit 2) instead of an uncaught `TypeError`; an unknown `actor` on replay is `SpineCorrupt` (exit 3, `log line N: unknown
actor 'robot'`) instead of an uncaught `ValueError`; `status --name 'ok\n'` is `SpineInvalid`
instead of succeeding; and the old-log walks differ because the corpus generator's v2 mutator
shifts the random stream.

## Version 3: hand edits

With no reference left to re-record from, version 3 edits the fixture in place:

- The six `corrupt logs: invalid utf8` CLI steps expect a corrupt log (exit 3, `SpineCorrupt`,
  `<ROOT>/docs/spec/ledger.events.jsonl line 6 is not valid UTF-8 (byte 0xff at column 13). Fix or
  truncate it by hand.`; for `do`, prefixed `command 0 of 1 failed (0 applied): ` as for every
  other corrupt log) instead of `UnicodeDecodeError`.
- The two `api` steps whose output includes the `claim_messages` summary say
  ``prefer `spine inbox --claim` `` instead of naming `spine.py`.

Every other line is byte-identical to version 2.

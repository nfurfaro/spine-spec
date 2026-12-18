# Frozen parity corpus

`parity.jsonl.gz` is the permanent regression test for the Rust port. It was recorded from the
Python reference implementation, which has since been removed; `tests/parity.rs` replays every
case through `spine-core` and `spine-wire` and requires byte-identical results. Do not regenerate
or edit it: a difference is a behaviour change in the Rust code. If a change is intended, say so in
the commit and update the affected cases deliberately.

How it was generated:

- Generator: `oracle/gen_corpus.py` (stdlib Python), run as `python3 oracle/gen_corpus.py` with
  CPython 3.14.4.
- Reference: `oracle/spine_core.py` with SHA-1 `e75bf4a5dab4cb718401a353a8e7033f1a1aa275`: the
  core of the original, unpublished Python implementation (SHA-1
  `9244ccb289a4981993c855d9ccdb08e7f40766d0`) with the four bug fixes listed below. That produced corpus version 2; versions 3 and 4
  (`"corpus_version"` in the meta line) are hand edits, described at the end of this file.
- Seeds: walks use `random.Random(seed)` for `seed in range(500)` (500 walks, 52,400 steps); the
  JSON, timestamp and OSC tables use `random.Random(7501)`. The first line (`"kind": "meta"`) records
  the same.
- The output is deterministic (gzip with `mtime=0` and no file name) and is stored gzip-compressed
  (about 4 MB; about 52 MB uncompressed). `tests/support/gunzip.rs` decompresses it with no
  dependencies.
- The generator exits non-zero if any recorded error is not a typed spine error (`SpineInvalid`,
  `SpineRejected`, `SpineCorrupt`, `InvariantViolation`), so the corpus holds no uncaught Python
  exceptions.
- Before the reference was removed, a 3,000-walk corpus (seeds `range(3000)`, 316,998 steps) also
  passed, for both version 1 and version 2.

Line kinds, in order: `meta`; `specs` (the `api describe` text); `json` (`json.loads`/`json.dumps`
parity cases); `epoch` (timestamp parsing); `osc` (OSC 7501 encoding); then one `walk` per seed.
A walk holds each step's command, actor, time, schema and outcome (error kind and exact message,
or the assigned ids, wake and claimed seqs, the encoded log line and the claim payload), the lapsed
claims and program status after each step, the final view, both `ledger.md` formats, program status
and OSC encoding, and corrupted copies of the walk's log (stored as `log[:head] + middle +
log[len - tail:]`) with the replay outcome of each.

## Version 2: four reference bugs fixed

Version 1 (reference SHA-1 `9244ccb2…`) recorded four bugs of the Python reference, and the port
mirrored them (`SpineError::Uncaught` carried the two uncaught exceptions). Version 2 fixes them in
both implementations as a deliberate behaviour change:

1. Replaying an entry whose `actor` is not `user`/`agent` raised `ValueError`
   (`'robot' is not a valid Actor`). Now a corrupt log: `log line N: unknown actor 'robot'`.
2. A command whose `type` was a list or object raised `TypeError` (`unhashable type`), live and on
   replay. Now invalid like any other unknown type: `unknown command type []` (on replay,
   `log line N: replay rejected: unknown command type []`).
3. `impl: proved` with `negative_controls=²` passed `str.isdigit` and then raised `ValueError` in
   `int()`, while `negative_controls=٤` (Arabic-Indic 4) was accepted. Now only ASCII digits count;
   any other value is rejected with the usual `impl 'proved' needs negative_controls=4 or more ...`.
4. Python's regex `$` also matches before a final newline, so ids, `client_msg_id`, host-contract
   ids, timestamps and OSC record ids ending in `"\n"` were accepted. Every pattern now matches the
   whole string (`re.fullmatch`); such values are invalid (an OSC record id is an invariant
   violation, as before for any malformed id).

Cases exercising each in the 500-walk corpus (v1 -> v2):

| Bug | Cases | v1 outcome | v2 outcome |
|---|---|---|---|
| 1 | corrupted `actor` (`robot`, `null`, `[1]`, or the other actor) | 49 `ValueError`, 22 `SpineCorrupt` | 63 `SpineCorrupt` |
| 2 | live steps with a list/object `type` | 135 `TypeError` | 215 `SpineInvalid` |
| 2 | corrupted `cmd.type` (`[]`, `{"a": 1}`, `"bogus"`) on replay | 65 `TypeError`, 23 `SpineCorrupt` | 78 `SpineCorrupt` |
| 3 | `negative_controls=²` / `=٤` | 12 `ValueError` / 17 accepted | 8 `SpineRejected` / 16 `SpineRejected` (plus a few rejected earlier as invalid) |
| 4 | id fields ending in `"\n"` | 5 accepted, 29 `SpineRejected`, 109 `SpineInvalid` | 138 `SpineInvalid` |
| 4 | timestamp table entries ending in `"\n"` | 2 accepted, 1 `SpineInvalid` | 3 `SpineInvalid` |
| 4 | OSC record ids ending in `"\n"` | 36 accepted, 2 `InvariantViolation` | 38 `InvariantViolation` |

The walk mutator also gained a `{"a": 1}` command type (v1 only used `[]` live), which shifts the
random stream: v2 walks are not step-for-step comparable to v1 walks, though seeds and step counts
(52,400) are unchanged.

## Version 3: timestamps take ASCII digits only

The reference parsed timestamps with Python's `\d`, which matches any Unicode decimal digit. spine
now accepts ASCII `0-9` only. With no Python left to regenerate from, the change was made by
editing the corpus in place:

- The `epoch` line: the 53 cases (of 284) whose `iso` contains a non-ASCII decimal digit now expect
  `SpineInvalid`, `timestamp '<iso>' is not ISO-8601 with an offset`. 52 were accepted in v2; one
  (`2026-١٣-01T00:00:00Z`) was already invalid, as out of range, and now fails earlier.
- The `meta` line: `corpus_version` is 3 and the note says so.
- Every other line is byte-identical to v2. No walk, JSON or OSC case contains such a timestamp
  (checked by scanning the decompressed corpus), and the parity test passes unchanged.

## Version 4: the `claim_messages` hint names `spine`

The `api describe` summary for `claim_messages` said ``prefer `spine.py inbox --claim` ``, the
Python script's name. It now says ``prefer `spine inbox --claim` ``. Edited in place: the `specs`
line (one occurrence) and the `meta` line (`corpus_version` 4 and its note). Every other line is
byte-identical to version 3.

# Changelog

All notable changes to this project are documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).
The event log format (`docs/spec/*.events.jsonl`) is the public contract: a change
that stops an existing log from replaying is a breaking change.

## [Unreleased]

### Added

- Rust workspace (`spine-core`, `spine-wire`, and the `spine` binary in crate
  `spine-spec`), ported from the Python reference implementation and held to it by
  frozen parity corpora (core: `crates/spine-wire/tests/corpus/`; CLI:
  `crates/spine/tests/fixtures/cli_golden.jsonl.gz`), which are now the reference: the
  Python implementation and the generators were removed after the port. The binary
  replaces `spine.py`; see DESIGN.md for the deliberate differences.
- A new browser UI ("paper"): a collapsible left sidebar (collapsed by default), the
  ledger as a list or as an evidence matrix (a toggle: each property and constraint
  against the model and code evidence levels it has reached), and a light/dark toggle.
- The `/spine` agent skill under `skills/spine/`, packaged as a Claude Code plugin
  with a marketplace manifest.
- `spine skill show [file]` and `spine skill list`: the agent guide (the method and
  its reference files, now under `guide/`) is embedded in the binary. The installed
  skill (`skills/spine/SKILL.md`) is a stub that runs `spine skill show`, so the
  instructions an agent follows cannot drift from the binary that executes them. The
  skill therefore needs the binary even for a session without the browser UI.
  `skill show` prints the file as is; it is the one command whose success output is
  not JSON.
- `spine --version`.
- `spine wait` no longer outlives the session. When the server it saw stops, or no
  server appears within 10 seconds of a wait with no `--timeout`, it prints
  `{"stopped": true, "messages": [], "note": ...}` and exits 0, where it used to wait
  forever. A bounded wait with no server still times out with exit 4.
- A worked example (`examples/notes-sync/`): a recorded session and the ledger it
  produced, checked by a test that its log still renders to it; and the README's demo
  GIF, both recorded from a real session by `scripts/demo/record.mjs`.
- `spine link`: prints a new one-time link to the running server's UI (see Security).
- Dual licensing under MIT OR Apache-2.0.
- CI on Linux and macOS: formatting, clippy, and the Rust tests (including both frozen
  corpora).

### Security

- The session token is never printed. `serve` prints, and `--open` passes to the
  browser launcher, a one-time link (`#c=<code>`) that the page trades once at
  `POST /api/pair` for the token. A code is spent on first use and expires unopened after
  10 minutes, so the link left in the launcher's command line (visible to other accounts
  through `ps`) or in a log an agent harness saved no longer grants access once opened. A
  second use is refused with a warning in the page and on `serve`'s stderr. `spine link`
  mints another link over a Unix socket in the owner-only runtime directory. The `#t=<token>`
  links of earlier builds are gone; `status`, `pane` and the "already running" error point
  at `spine link`.

### Changed (behaviour; parity corpus v4, CLI fixture v3)

- An event log that is not valid UTF-8 is a corrupt log (exit 3), named like a partial or
  blank line: `<log> line 6 is not valid UTF-8 (byte 0xff at column 13). Fix or truncate it
  by hand.` It was an unclassified `UnicodeDecodeError` (exit 70). Six recorded CLI steps
  changed (fixture v3).
- `api describe claim_messages` says ``prefer `spine inbox --claim` `` (it still named
  `spine.py`). One recorded line in each corpus changed (parity corpus v4).

- Timestamps take ASCII digits `0-9` only. The Python reference accepted any Unicode
  decimal digit (`٢٠٢٦-…`, `２026-…`); those are now `not ISO-8601 with an offset`
  (exit 2; exit 3 on replay). spine and `spine.py` always wrote ASCII timestamps, so
  only a hand-edited log can be affected. The parity corpus is version 3: 53 of the
  284 timestamp cases were edited deliberately; no walk changed.

### Changed (behaviour; parity corpus v2)

- Replaying a log entry with an unknown `actor` is a corrupt-log error (exit 3) naming
  the line (was an uncaught `ValueError`).
- A command whose `type` is not a string is `unknown command type …` (exit 2; exit 3 on
  replay) (was an uncaught `TypeError`).
- `impl: proved` reads `negative_controls` in ASCII digits only.
- A trailing newline is rejected in ids, `client_msg_id`, host-contract ids, timestamps
  and OSC record ids, and in the shell's `--name`, note targets and Rex session/block
  ids (Python's `$` matched before a final newline). A negative-number argument is
  ASCII digits only.
- Errors spine does not classify (an OS error, an undecodable or malformed file, a
  thread that can't start) exit 70 (was 1), still with the one-line JSON error on
  stderr.
- `spine stop` returns only once the server has shut down and removed `server.json`
  (waiting up to 5 s; otherwise it fails with exit 1 and says so). A `server.json` left
  by a server that died is removed.
- Both corpora regenerated as version 2 (core reference SHA-1 `e75bf4a5…`; CLI
  provenance in `crates/spine/tests/fixtures/README.md`).

### Security

Shell hardening; each diverges on purpose from the Python reference, which had the same
bug (details in DESIGN.md, "Shell behaviour that differs from the reference"):

- HTTP request smuggling: a response sent before the request body is fully read now
  says `Connection: close` and ends the connection, so body bytes are never parsed as
  a request; `Transfer-Encoding`, a repeated or non-numeric `Content-Length`, and
  malformed header lines (no colon, whitespace before it, obs-fold) are refused with 400.
- `render` no longer writes through a symlink planted at the temp path; `.spine/`, the
  runtime directory and `.spine/.gitignore` must not be symlinks and must be owned by
  the user, and are never chmodded or written through a symlink.
- `stop` signals the recorded pid only after the server on the recorded port proves its
  identity (a random `server_id` in `server.json`, answered at `GET /server-id`);
  otherwise it reports a stale `server.json`, removes it, and signals nothing.
- A `server.json` pid that is missing, zero or negative is rejected as a corrupt runtime
  file instead of addressing a process group (or overflowing on `i32::MIN`).
- The session token is no longer embedded in the served page, where anything that could
  reach the port (such as another account on the same machine) could read it. `spine
  serve` prints the link to open as `http://127.0.0.1:PORT/#t=<token>`: the token rides
  in the URL fragment, which browsers never send to the server, and the page removes it
  from the address bar. It is never written to disk; `server.json` and `status` show the
  key-less URL.

### Fixed

- For a named spec (`--name`), every hint that tells a person or agent which `spine`
  command to run now includes `--name <spec>`, so following it reaches that spec, not
  the default one: the `link` notes from `serve`, `link`, `status` and `pane`, the
  browser's "No key" panel and link errors, the `already running`, `no server` and
  socket errors, and `wait`'s stopped notes. Hints for the default spec are unchanged.
- `serve` survives `accept()` running out of descriptors or memory (backs off and
  retries), serves at most 64 connections at once, and bounds the time to receive a
  request head or body overall (slow-trickle clients).
- A thread that can't start is a typed error instead of a panic, and `server.json` is
  removed on every `serve` exit path once written.
- Two servers for one spec can no longer start at once.
- SSE snapshots are delivered in the order they were taken.
- A command whose append succeeded is reported as committed even if the log's file key
  can't be read afterwards.
- Directories are fsynced after atomic renames and after the log is created.
- A signal arriving while the server drains an unread request body no longer cuts the
  drain short (which could reset the connection before the peer read the response).

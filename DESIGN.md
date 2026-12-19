# spine: design

spine grows a specification by having a person rule on small concrete scenarios that an adversarial agent proposes. This document describes how the code is laid out, the rules each part follows, and how the code is held to the behaviour recorded from the original Python implementation.

## Crates

| Crate | Role | Dependencies | I/O |
|---|---|---|---|
| `spine-core` | Domain types, typed commands, the transition function `apply`, invariants, claim leases, evidence rules, program status | none | none |
| `spine-wire` | Untrusted JSON → typed commands (parse, don't validate); log entries (encode, replay); the `view` and claim payloads the UI and CLI read; `ledger.md` rendering; OSC 7501 encoding; the command reference (`api list/describe`) | `spine-core`, `serde_json` | none |
| `spine-spec` (binary `spine`) | Imperative shell: CLI, flock-guarded append-only log store, localhost HTTP + SSE server, embedded UI, terminal status writer, optional Rex integration | `spine-core`, `spine-wire`, `serde_json`, `rustix` (flock, `O_NOFOLLOW` opens, kill without `unsafe`), `signal-hook` (SIGTERM/SIGINT to a flag) | all of it |

The clock, the filesystem, processes and the network exist only in the shell. Time enters the core as a `Timestamp` the wire layer has already parsed.

## Verus readiness (`spine-core`)

`spine-core` is meant to be proved with [Verus](https://github.com/verus-lang/verus) later (spine's own Phase 6). So that a proof doesn't need a rewrite, the crate follows these rules now:

1. **No dependencies, no `unsafe`, no `dyn`, no closures stored in data, no floating point.**
2. **Collections in `State` are `Vec`s** of small structs, looked up by id with plain loops. No `HashMap`/`HashSet`. Sizes are bounded by the parse limits (`MAX_LIST`, etc.), so linear search is fine.
3. **No panics on any input.** No `unwrap`, `expect`, unchecked indexing or arithmetic that can overflow in `apply` or `check_invariants`. Use `get`, checked arithmetic and typed errors.
4. **The transition is a total, pure function:** `apply(&State, &Command, &Timestamp) -> Result<(State, Outcome), SpineError>`. It clones, mutates the clone, runs `check_invariants`, and returns. A rejected command leaves the caller's state untouched.
5. **Prefer `while`/`for` loops to iterator adaptor chains** in `apply` and `check_invariants`. Verus handles loops with invariants far better than closures.
6. **Invariants are one function** (`check_invariants(&State) -> Result<(), SpineError>`), each check a named, commented condition, so each can later become a Verus `spec fn` with the same name.
7. **Enums are exhaustive and matched without wildcards** (`clippy::wildcard_enum_match_arm` is denied workspace-wide).

String content (titles, story text) is opaque payload to the core: length limits are checked by the wire parser, not reasoned about in the core.

## The reference: frozen corpora

spine was ported from a Python implementation, which was the behavioural reference during the port and has since been deleted, along with the generators that recorded its behaviour. **The reference is now the frozen corpora**, recorded from it and committed:

- `crates/spine-wire/tests/corpus/parity.jsonl.gz` (core and wire layer): 500 seeded random walks of both actors' commands, with timestamps, rejected commands, schema-1 entries, lapsed leases and every command type. Per step it holds the outcome (accepted, or the error kind **and exact message**), each encoded log line and claim payload; per walk the final `view`, both `ledger.md` renderings, program status and its OSC 7501 encoding, and the replay of corrupted copies of the log. `crates/spine-wire/tests/parity.rs` requires all of it to match, byte for byte for log lines and `ledger.md`. How it was generated is in `crates/spine-wire/tests/corpus/README.md`.
- `crates/spine/tests/fixtures/cli_golden.jsonl.gz` (the shell): CLI sequences (every subcommand and its error paths, ledger states, corrupt logs, named specs, `server.json` states, old logs with lapsed claims, random walks) with the reference's exit code, stdout, error kind and message, and the resulting log and `ledger.md` bytes after each step. `crates/spine/tests/cli_golden.rs` replays it through the binary. How it was generated is in `crates/spine/tests/fixtures/README.md`.

The core corpus is version 4 and the CLI fixture version 3: both were recorded from the reference with the bugs below fixed, then edited by hand for later deliberate changes (timestamps, the `claim_messages` hint, invalid UTF-8; see below and each corpus README). Both are frozen: they cannot be regenerated (the generators are gone), and must not be edited casually. A difference is a behaviour change in the Rust code; if one is intended, make it deliberately, say so in the changelog, and update the affected cases (or, for a difference that cuts across many cases, apply it in the harness as an explicit, counted rule, as `cli_golden.rs` does for exit 70 and the `status` link note). The **event log format is the public contract**: logs written by the Python implementation replay identically in spine.

Log lines are `json.dumps(entry, ensure_ascii=False, sort_keys=True, separators=(",", ":"))` in Python; `spine_wire::pyjson` reproduces those bytes (and Python's `json.loads` errors and `repr`).

### Reference bugs fixed in corpus v2

The first corpus recorded four bugs of the Python core, and the port mirrored them. They are now fixed in both, as a deliberate, versioned behaviour change (corpus version 2; see `crates/spine-wire/tests/corpus/README.md` and `crates/spine/tests/fixtures/README.md`):

1. Replaying an entry whose `actor` is not `user`/`agent` is a corrupt log (exit 3, `log line N: unknown actor 'robot'`).
2. A command whose `type` is a list or object is an unknown command type (`SpineInvalid`, exit 2; corrupt on replay, exit 3).
3. `impl: proved` counts `negative_controls` in ASCII digits only; `²`, `٤`, `４` are rejected like any non-number (exit 1).
4. Every pattern matches the whole string: ids, `client_msg_id`, host-contract ids, timestamps and OSC record ids ending in `"\n"` are invalid. The shell's own patterns are fixed the same way (`--name`, note targets, Rex session and block ids), and an argument counts as a negative number (a value, not an option) only with ASCII digits.

### Timestamps take ASCII digits only (corpus v3)

The reference matched timestamps with Python's `\d`, which accepts any Unicode decimal digit, so `٢٠٢٦-01-01T00:00:00Z` parsed as 2026. spine accepts `0-9` only; anything else is `not ISO-8601 with an offset`. Only the corpus's timestamp table exercised this (53 of 284 cases; no walk), and those cases were edited by hand, not regenerated. Other numbers keep the reference's rules: CLI flags such as `--port` still accept Unicode digits, as Python's `int()` does.

`spine-core` and `spine-wire` no longer produce an uncaught-exception error (`SpineError::Uncaught` and `PyExc` are gone). Any error the shell does not classify exits 70.

### Shell behaviour that differs from the reference

Deliberate, and small:

- Program name: usage errors and help say `spine`, not the Python script's name; the UI's inbox command, Rex nudges and `pane` name the `spine` executable (absolute path) instead of a `python3` command line. Help and usage text follow argparse's shape but are not byte-identical; usage errors still exit 2.
- An event log that is not valid UTF-8 is a corrupt log (`SpineCorrupt`, exit 3) naming the line and byte, like a partial or blank line; Python let `UnicodeDecodeError` escape.
- Errors the shell does not classify (an unreadable file, an OS error, undecodable bytes in a file other than the log, a malformed `server.json` or `notes.json`) print the usual one-line `{"ok": false, "error": <exception name>, "message": ...}` on stderr instead of a Python traceback, and exit **70** (Python's uncaught exceptions exited 1).
- **The session token is never printed; links are one-time.** The server never substitutes the token into the page (Python served it in a `<meta>` tag, so anything that could `GET /` on the port, such as another account on the machine, got the key), never prints it and never writes it to a file: `server.json` keeps the key-less URL. `serve` prints `url` as `http://127.0.0.1:PORT/#c=<code>` (and `base_url` without it, and a `link` note); `--open` opens that link. The page posts the code to `POST /api/pair` (the one API call that needs no token; it is host- and origin-checked like the rest) and gets the token back, keeps it in `sessionStorage`, and removes the fragment from the address bar. A code pairs once and expires unopened after 10 minutes: `pair::Links` is the state machine (issued → spent; only its SHA-256 is kept; at most 32 remembered), property-tested against a model on seeded random schedules. Refusals say why: 409 already used (also logged to stderr), 410 expired, 401 unknown. So the link in the browser launcher's argv (`ps`) and in a log a harness saved is worthless once opened. `spine link` mints a new link: it connects to `.spine/<spec>/link.sock`, a Unix socket (0600) the server binds in its runtime directory (0700, owned and opened `O_NOFOLLOW`), and gets one JSON line back. The socket is bound and connected relative to the opened directory (`fchdir`, while the process has one thread), so a deep repository can't exceed `sun_path`'s limit. `status` adds a `link` note to a running server's entry pointing at `spine link`; `pane` reports the key-less URL and the same note.
- **`stop` waits for the shutdown.** After signalling, it waits (up to 5 s, under the runtime lock) until `server.json` is gone, which `serve` removes as its last step after closing its listener; if the pid has died without removing it, `stop` removes the stale file. Otherwise it fails (`SpineRejected`, exit 1) and says the server did not shut down. Python returned at once, so a caller that looked right after still saw `server.json`.
- The UI is new (a different page from the reference's); only its HTTP contract is the reference's.
- HTTP responses carry no `Server` header (Python sent `BaseHTTP/0.6 Python/x.y`); every other header, status line and body matches.
- JSON input with `NaN`/`Infinity` (accepted by Python's `json.loads`) is rejected as invalid JSON: `serde_json::Value` cannot hold it (a documented `pyjson` gap).
- `fsync` is plain `fsync(2)` as in Python (not `F_FULLFSYNC` on macOS). Unlike Python, the directory is also fsynced after each atomic rename (`server.json`, `notes.json`, `ledger.md`) and after the log file is created.
- `wait` ends when the session does: once a server it saw is gone, or none appeared within 10 seconds of a wait with no `--timeout`, it prints `{"stopped": true, ...}` and exits 0. The reference waited forever, which left an agent's background waiter running after `stop`. Bounded waits with no server are unchanged (exit 4), as the frozen CLI fixture records.
- `skill` (`show`, `list`) and `--version` are new: the reference had neither. `skill show` writes an embedded guide file to stdout unchanged, so it is the one command whose success output is not JSON; `skill list` and every error follow the usual JSON contract. The top-level usage line gains `[--version]`.

Hardening, where the reference had the same bug (security and robustness win over parity):

- **HTTP framing (request smuggling).** Python answered a POST it rejected before reading the body (403/415/413/400) and kept the connection alive, so the body was parsed as the next request with attacker-chosen headers. Now any response sent while body bytes may be unread (a rejected POST, a GET or other request with a nonzero `Content-Length`, a body cut short) carries `Connection: close`, and the connection ends after a bounded drain (so the peer reads the response rather than a reset). Keep-alive continues only after a fully consumed body. `Transfer-Encoding` (any value) and a repeated `Content-Length` are answered 400 and close. `Content-Length` must be `1*DIGIT`; anything else (`+5`, `-1`, `1_0`, which Python's `int()` took) is `400 bad Content-Length` and closes.
- **Strict header lines.** Python ignored a header line without a colon, trimmed whitespace before the colon, and treated an obs-fold continuation as a header of its own. Each of those, and a field name that is not an RFC 9110 token, is now 400 (`Bad header line`) and closes. Every header line counts toward the 100-line limit.
- **Deadlines and limits.** Reading a request's head (keep-alive idle time included) and reading its body each have an overall 30 s deadline, so trickled bytes can't hold a connection open indefinitely (Python had only a per-read 30 s timeout). At most 64 connections are served at once; more are closed on accept. Each connection uses one descriptor (no `try_clone`).
- **Accept loop.** `EMFILE`/`ENFILE`/`ENOBUFS`/`ENOMEM`/`ECONNABORTED` (and the network errors Linux reports through `accept`) are reported once on stderr and retried after 100 ms instead of ending `serve`; only errors that mean the listener itself is broken end it. `server.json` is removed on every exit path once written, and a cleanup error is reported along with (not instead of) the serve error.
- **Threads.** A thread that can't be started is a typed error (`RuntimeError: can't start new thread (...)`, exit 70) instead of a panic: for a connection, the connection is dropped; for `serve`'s watch thread or `--open`'s reaper, `serve` fails and removes `server.json`; for a Rex nudge, it is reported on stderr like any failed nudge (the command is already committed; a lapsed-claim nudge is retried on a later tick); for `run`'s pipe readers, the child is killed and reaped. Diagnostics go through a stderr writer that can't panic (no `eprint!`/`print!`).
- **No writes through symlinks.** `render` writes `ledger.md` through a uniquely named temp file created `O_CREAT|O_EXCL|O_NOFOLLOW`, then renames it (Python wrote a fixed `.ledger.md.tmp` with a plain `open`, following a planted symlink). `.spine/`, the runtime directory and `waiters/` are created with `mkdirat` and opened `O_NOFOLLOW` relative to their checked parent; each must be a directory owned by the user (else `SpineRejected`, exit 1) and is chmodded through its descriptor. `.spine/.gitignore` is created exclusively; an existing one must be a regular file owned by the user. `wait`'s heartbeat file is opened `O_NOFOLLOW`.
- **`server.json` pids.** A `pid` that is missing, zero or negative is a corrupt runtime file: `ValueError: server.json pid N is not a positive process id ...` (exit 70), from `status`, `stop`, `serve` and `pane` alike. Python probed or signalled process groups for these (`kill(0, ..)` is the caller's own group, `kill(-1, ..)` every process the user owns), and `-pid` overflowed for `i32::MIN`.
- **One server per spec.** `serve` checks for a running server and writes `server.json` while holding the runtime lock, so of two servers starting at once exactly one runs (Python checked, bound, then wrote, leaving a window). `pane` still checks before launching; the server it launches refuses if another won the race.
- **`stop` confirms identity before signalling.** `server.json` records a random `server_id` (not the token); the server answers `GET /server-id` (host-checked, unauthenticated) with it. `stop`, under the runtime lock, signals the recorded pid only if the recorded port answers with that id; otherwise (pid reused after a crash, an older `server.json` without an id, nothing listening) it reports `"stopped": false` with a `stale server.json` reason, removes the file and signals nothing.
- **SSE ordering.** A broadcast takes its snapshot and queues it to every client under one lock, so a slower, older snapshot can't be delivered after a newer one (Python could interleave them).
- **A committed append is reported as committed.** If reading the log's file key fails after a successful append, the store drops its cache and returns success (Python raised, reporting a durable write as failed).

### Reference shell quirks kept for parity

Found during the port; matched, not fixed (candidates for the same kind of deliberate change):

- A slow SSE client whose queue fills is dropped from the broadcast list but its stream stays open with keepalives only, so that tab stops updating until it reconnects.
- An uncaught error in the watch loop (for example an unreadable `notes.json`) ends the watch thread for the rest of the server's life (no more pushes, nudges or terminal status), and an uncaught error in a request handler closes the connection without a response (for example a non-ASCII `X-Spine-Token`, which makes `compare_digest` raise).
- A malformed `notes.json` or `server.json` is an unclassified error (exit 70), not a corrupt-log error.
- HTTP/0.9 and unparseable request lines are answered with the bare error page (no status line), as `BaseHTTPRequestHandler` does.

## Shell structure (`crates/spine`)

| Module | Role |
|---|---|
| `cli` | argparse-compatible argument parsing and the subcommands |
| `paths`, `fsx` | where a spec lives; private atomic writes, the flock, the append-only log |
| `store` | read-replay-append under the flock (cached by file identity); `ledger_status` (prefix search with `Replayer`) |
| `notes` | the user's private notes |
| `runtime`, `server`, `http` | snapshots, SSE fan-out, the watch loop; routes and security checks; a minimal HTTP/1.1 connection on `std::net` with a thread per connection |
| `status` | OSC 7501 writer (dedupe, clear on close, disable on write error) |
| `rex`, `proc` | optional Rex nudges and `pane`; child processes with timeouts, pid probes |
| `clock`, `py`, `sha256`, `error` | the injected clock; Python semantics the reference relies on; SHA-256 for long record ids; typed shell errors |

The clock is injected (`Clock`), so the core and every snapshot see a `Timestamp` the shell made; randomness is used only for the session token, one-time link codes and the server id (`/dev/urandom`). No `unwrap`/`expect`/`panic` outside tests (denied in the library).

## Exit codes

| Code | Meaning |
|---|---|
| 0 | ok |
| 1 | rejected: well-formed but not allowed now, or an outside step failed |
| 2 | invalid: malformed command or arguments |
| 3 | corrupt log: it fails replay |
| 4 | `wait --timeout` elapsed |
| 70 | internal error: a broken invariant (a bug), or a failure the shell does not classify (an OS error, an undecodable or malformed file other than the event log) |

## Platforms

macOS and Linux. Build locally with `cargo build --release` or `cargo install --path crates/spine`.

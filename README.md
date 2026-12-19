# spine

**Grow a specification by ruling on concrete scenarios a lawful-evil AI agent proposes.**

spine is an agent skill plus a small CLI and browser UI. An AI coding agent proposes short, concrete "what if" scenarios against a draft spec; you rule on each one (**Never**, **Fine**, or **It depends**); every ruling becomes a constraint, a freedom, or a missing concept in an append-only log. Scenario by scenario, the spec crystallizes.

> **Status:** early. The `spine` binary is a Rust port of an earlier Python implementation; it is held to that implementation's behaviour by frozen corpora recorded from it, which are now the reference (see [DESIGN.md](DESIGN.md)).

![A spine session: the agent drafts a boundary, the user rules on scenarios in the browser, and each ruling lands in the ledger](docs/demo.gif)

*A real session, recorded headlessly: the worked example in [`examples/notes-sync/`](examples/notes-sync/), whose ledger is [here](examples/notes-sync/docs/spec/ledger.md).*

## Quickstart

You need macOS or Linux, Rust 1.85 or later ([rustup](https://rustup.rs)), and an AI coding agent that can run shell commands. Claude Code is shown; [other agents](#set-up-your-agent) work too.

1. **Install the CLI** (about a minute to build):

   ```sh
   cargo install --git https://github.com/nfurfaro/spine-spec spine-spec --locked
   spine --version
   ```

2. **Give your agent the skill.** In Claude Code:

   ```text
   /plugin marketplace add nfurfaro/spine-spec
   /plugin install spine@spine-spec
   ```

3. **Start a session** in the repository you want to specify, with one line about what it is:

   ```text
   /spine:spine a sync engine for an offline-first notes app
   ```

4. **Rule on scenarios** in the browser tab that opens: adjust the first draft, then answer **Never**, **Fine** or **It depends** to each short story the agent shows you.

5. **Commit the result** once the agent has persisted it: `docs/spec/ledger.md` and `docs/spec/ledger.events.jsonl`.

To look around before involving an agent, serve the finished worked example from a checkout of this repository:

```sh
spine serve --root examples/notes-sync --open     # stop it with: spine stop --root examples/notes-sync
```

## Why

People are bad at writing universal rules from a blank page and good at judging a concrete case. Ask someone "what are the invariants of your sync engine?" and you get silence or platitudes. Show them "your phone and your laptop both edit the same note offline, and the laptop's clock is two hours fast; when they reconnect, the laptop's edit wins" and they will tell you at once whether that is acceptable.

spine turns that into a method. The agent plays a *lawful-evil implementer*: it obeys the letter of your current draft while looking for ways to violate its spirit, and shows you each loophole as a two-to-four-step story in plain language. Your answers generalize into rules.

A spec is settled when you would be happy with **any** program that satisfies it.

## How a session goes

1. **Seed.** The agent reads your project and drafts a *spine boundary*: the pure core's state, the closed set of events it accepts, the effects it emits, and everything left outside (clocks, disk, network, UI). It also ranks 4–8 candidate properties. You adjust the draft; you never start from a blank page.
2. **Adversary.** One scenario at a time, drawn from four lenses: a hostile world (clock jumps, duplicate or lost events, failed writes), liveness (can anything stall forever?), attackers and untrusted callers, and edge cases. Each scenario shows what you probably expect and what the current rules actually allow. You rule:
   - **Never** → a constraint (`C#`), with the scenario kept as its witness.
   - **Fine** → a freedom (`F#`): deliberately allowed, not an oversight.
   - **It depends** → a missing concept (`M#`): the draft lacks something the answer depends on, so the state grows.
   A ruling that contradicts an earlier one is surfaced as a conflict, never silently overwritten.
3. **Audit.** When the adversary runs dry, the agent re-probes constraints, checks each has a non-trivial witness, and promotes hidden assumptions about the environment into named host contracts (`H#`).
4. **Persist.** The spec is frozen and rendered to `docs/spec/ledger.md` from the event log `docs/spec/ledger.events.jsonl`. Commit both.
5. **Optional: Quint.** For critical state machines, the ledger becomes an executable [Quint](https://quint-lang.org) model, checked by simulation, mutation testing and bounded model checking. Surviving mutants come back to you as new scenarios.
6. **Optional: Verus.** For Rust cores, a [Verus](https://github.com/verus-lang/verus) refinement proof ties the real code to the model.

Inside a repository the session runs in a live browser UI served on localhost: the boundary, the property ranking and every earlier ruling stay on screen while you rule, and you can challenge an item or propose a change to the draft at any time. Outside a repository the agent asks the same questions through its harness's multiple-choice prompt.

### What it looks like

![A scenario card: a four-step story, what you probably expect beside what the current rules say, and Never / Fine / It depends options](docs/screenshots/scenario.png)

*A scenario. The story is two to four plain steps; the two boxes contrast what you probably expect with what the current draft allows.*

![A scenario that touches an earlier ruling, which is listed above the options](docs/screenshots/conflict.png)

*A ruling that would contradict an earlier one is surfaced with the item it touches, never silently overwritten.*

![The ledger in dark mode: constraints, each with its witness story, the scenario it came from, and its evidence labels](docs/screenshots/ledger-dark.png)

*The ledger. Each constraint keeps its witness, the scenario it came from, and an honest evidence label.*

For a complete small session, with a conflict between two rulings and how it was resolved, see the worked example in [`examples/notes-sync/`](examples/notes-sync/). The full method is in [`guide/spine.md`](guide/spine.md) (the text `spine skill show` prints), and there is an illustrated walkthrough in [`guide/references/how-it-works.html`](guide/references/how-it-works.html).

## Install

spine runs on **macOS and Linux**. There are no prebuilt binaries yet: build it from source with Rust **1.85 or later** ([rustup](https://rustup.rs)). Either straight from the repository, as in the [Quickstart](#quickstart), or from a checkout:

```sh
git clone https://github.com/nfurfaro/spine-spec
cd spine-spec
cargo install --path crates/spine --locked     # installs `spine` into ~/.cargo/bin
```

Or build without installing and put `target/release/spine` on your `PATH` yourself:

```sh
cargo build --release
```

Check that the agent will find it:

```sh
spine --version
spine skill list
```

### One artifact carries the instructions

The agent's instructions (the method and its command reference) are embedded in the `spine` binary and printed by `spine skill show`. The skill your harness installs is a stub that says to run that command. So the instructions an agent follows always match the binary that executes them: updating the plugin without rebuilding the binary, or the reverse, cannot leave the two out of step. To update spine, rebuild the binary.

The optional later phases need their own tools, which spine never installs for you: [Quint](https://quint-lang.org) (and a JDK 17+ for `quint verify`) for Phase 5, and [Verus](https://github.com/verus-lang/verus) for Phase 6. [`guide/references/veil/Dockerfile`](guide/references/veil/Dockerfile) builds a container with Quint and Veil.

## Set up your agent

### Claude Code

Add this repository as a plugin marketplace and install the plugin, from inside Claude Code:

```text
/plugin marketplace add nfurfaro/spine-spec
/plugin install spine@spine-spec
```

Then, in the repository you want to specify:

```text
/spine:spine a sync engine for an offline-first notes app
```

Plugin skills are namespaced by plugin, hence `/spine:spine`. If you would rather type `/spine`, copy or symlink [`skills/spine/`](skills/spine/) to `~/.claude/skills/spine/` (all projects) or `.claude/skills/spine/` (one project) instead of installing the plugin.

The plugin ships only a stub skill that runs `spine skill show`. The `spine` binary must be built and on your `PATH` as described under [Install](#install); without it the skill stops and says so.

### Other agent harnesses

Any agent with a shell can run a session. Pick whichever your harness supports:

- **Skills in the `SKILL.md` format:** copy [`skills/spine/`](skills/spine/) (one small file) into the harness's skills directory.
- **An instructions file** (`AGENTS.md` or similar): add one line, for example: *"To elicit or evolve a specification, run `spine skill show` and follow what it prints."*
- **Neither:** ask the agent to run `spine skill show` and follow it.

The agent needs:

- a shell, to run `spine` (every change is a JSON command: `spine do --root <repo> --json '<command>'`; `spine api describe <type>` prints any command's fields and a working example);
- a way to run a command in the background and be woken when it exits (`spine wait`), so it notices your rulings in the browser.

The command reference is `spine skill show references/ui-workflow.md` ([`guide/references/ui-workflow.md`](guide/references/ui-workflow.md)).

#### omp

Tested with omp 18.21.0 in print mode. omp reads skills from `~/.agents/skills/`:

```sh
mkdir -p ~/.agents/skills
ln -s "$PWD/skills/spine" ~/.agents/skills/spine    # from your spine-spec checkout; or copy the folder
```

Then, in the repository you want to specify, ask for the skill by name ("use the spine skill to ..."). omp finds it from its description, runs `spine skill show`, and wakes on your rulings through a background `spine wait`. In print mode pass `--wait-async`, so the run stays alive for those wake-ups:

```sh
omp -p --wait-async "Use the spine skill: a seat reservation core for a small venue box office"
```

#### Codex

Tested with Codex CLI 0.163.0 in `codex exec`. Codex reads the same `~/.agents/skills/` directory, so the symlink above is all it needs. It runs `spine serve` as a long-running command and blocks on `spine wait` in the foreground, so it needs no background wake-up; when the server stops, `wait` reports it and Codex ends the session.

```sh
codex exec -s workspace-write -c sandbox_workspace_write.network_access=true \
  "Use the spine skill: a seat reservation core for a small venue box office"
```

The test ran with the workspace-write sandbox and network access enabled, since the server listens on localhost and writes `docs/spec/` and `.spine/` inside the repository. Whether a stricter sandbox also works was not tried.

### Rex (optional)

If you use Rex, a terminal multiplexer, `spine pane` runs the server in a split beside the agent's pane, badges the tab when your ruling is needed, and nudges the agent when you answer. Everything works without it.

## Honest evidence, on two axes

Every property and constraint carries an evidence label on two independent axes, and the ledger never claims more than was actually run.

| Axis | What it measures | Labels, weakest to strongest |
|---|---|---|
| `spec` | How well the **model** is checked | `chat-elicited` → `quint-simulated` → `mutant-tested` → `model-checked` |
| `impl` | How well the **code** is checked, and its bridge to the model | `none` → `unit-tested` → `itf-conformance` → `DST/fuzzed` → `proved` |

Strong code evidence never stands in for a model, and the reverse. The core enforces the gates:

- Anything above an axis floor needs the exact command, seed and bounds that produced it.
- For an item with a model, `impl: DST/fuzzed` and `impl: proved` require `impl: itf-conformance` first (the code is first shown to conform to the model).
- `impl: proved` requires `spec: mutant-tested` or better, and names the theorem, the prover, at least four negative controls, and the human audit surface.
- Rewording a property resets both axes.

The ledger shows one ceiling per axis: the weakest active label.

## Developing spine

Working on spine itself, from a checkout:

```sh
cargo test --workspace                                      # includes both frozen corpora
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings       # CI runs these three on Linux and macOS
cargo run -p spine-spec -- serve --root examples/notes-sync --open   # try the UI on the worked example
```

Things that are not obvious from the layout:

- **The UI and the agent guide are compiled into the binary.** After editing `ui/spine_ui.html` or anything under `guide/`, rebuild and restart the server (`spine stop`, then `serve` again) to see the change. A running server keeps serving what it was built with.
- **Agent instructions live in `guide/`, not in `skills/spine/SKILL.md`.** The skill is a stub and a test keeps it one. A new file under `guide/` must also be listed in `crates/spine/src/guide.rs`, or a test fails.
- **Behaviour is pinned by frozen corpora.** A test that fails against `parity.jsonl.gz` or `cli_golden.jsonl.gz` means the change altered recorded behaviour; [DESIGN.md](DESIGN.md) says how to make such a change deliberately. The event log format is the public contract.
- **The workspace version and `.claude-plugin/plugin.json` move together** (a test checks it). Claude Code only offers a plugin update when that version changes.
- **The README's GIF and screenshots are recorded, not drawn:** see [`scripts/demo/README.md`](scripts/demo/README.md).

[DESIGN.md](DESIGN.md) covers the crate boundaries and the rules each crate follows.

## Repository layout

| Path | What |
|---|---|
| `crates/` | The Rust implementation: `spine-core` (pure transition function), `spine-wire` (parsing, log encoding, rendering), `spine` (the CLI and server; crate `spine-spec`) |
| `ui/` | The browser UI, embedded in the binary |
| `guide/` | The agent guide and its references, embedded in the binary (`spine skill show`) |
| `skills/spine/` | The skill a harness installs: a stub that runs `spine skill show` |
| `examples/notes-sync/` | A worked example: a recorded session and the ledger it produced |
| `scripts/demo/` | Records the worked example and `docs/demo.gif` from a real session (Node, headless Chromium) |
| `.claude-plugin/` | Claude Code plugin and marketplace manifests |
| `DESIGN.md` | Crate rules, the frozen reference corpora, exit codes |

## Platform support

macOS and Linux. Windows is not supported.

## License

Licensed under either of

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE))
- MIT license ([LICENSE-MIT](LICENSE-MIT))

at your option.

Unless you explicitly state otherwise, any contribution intentionally submitted for inclusion in this work by you, as defined in the Apache-2.0 license, shall be dual licensed as above, without any additional terms or conditions.

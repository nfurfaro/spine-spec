# Worked example: offline notes sync

A short `/spine` session, recorded from a real run: the agent's side through the `spine` CLI, the
user's rulings clicked in the browser UI. The result is [`docs/spec/ledger.md`](docs/spec/ledger.md),
rendered from the event log beside it, [`docs/spec/ledger.events.jsonl`](docs/spec/ledger.events.jsonl).
In a real project both live in that project's own `docs/spec/`.

## What happened

**Seed.** The agent drafted a boundary (the state is each note's title and body, plus each device's
unsynced edits; the outside world is device clocks, network, disk and the sync server) and ranked
three properties: no acknowledged edit is lost (P1), devices that have seen the same edits converge
(P2), and replaying a device's log rebuilds what it showed (P3).

**Adversary.** Five scenarios, one at a time:

1. *The laptop thinks it is two hours later than the phone* (hostile world). A delete made earlier on a
   fast-clocked laptop beats a later rewrite on the phone. Ruled **Never**, so it became **C1**: a device
   clock never decides which edit wins.
2. *Two devices change the same note while offline* (edge case). Ruled **It depends**, with the
   context "different lines should just merge; if it's the same line, keep both and show me". That
   answer needs lines, which the state didn't have: missing concept **M1**, plus constraint **C2**
   (concurrent edits are never silently dropped).
3. *A note deleted on one device is edited on another.* Ruled **Fine**: **F1**, an edit may bring a
   deleted note back (P1 says the edit can't be lost).
4. *Two notes arrive in a different order on each device.* **Fine**: **F2**, as long as they converge.
5. *A deleted password comes back from an old tablet* (attacker). This touches F1, and the UI says
   so. Ruled **Never**: **C3** replaces F1. A stale copy's edit stays on that device as a recovered
   draft, so P1 still holds and the deleted note stays deleted.

The conflict in scenario 5 is the method working as intended: a later ruling contradicted an
earlier one, and it was surfaced and resolved explicitly (C3 *supersedes* F1, which stays in the
ledger, struck through), never silently overwritten.

**Audit and persist.** M1 was resolved by growing the state (notes became lists of lines with
stable ids), the environment assumptions became host contracts **H1** (an fsynced write survives a
crash) and **H2** (the sync server delivers each accepted edit at least once), and the spec was
frozen as epoch e1.

## What it does not claim

Every property and constraint is at the evidence floor: `spec=chat-elicited`, `impl=none`. Nothing
here was model-checked or tested, so the ledger says so. The next steps would be the optional Quint
phase (simulate, mutation-test and model-check P1, P2 and C1 to C3) and then tests or a proof for an
implementation.

## Reproducing it

`node scripts/demo/record.mjs` replays this session against a fresh `spine serve` and rewrites both
files (and the README's `docs/demo.gif`); see [`scripts/demo/README.md`](../../scripts/demo/README.md).
A test (`crates/spine/tests/example.rs`) checks that the committed log still renders to the
committed ledger.

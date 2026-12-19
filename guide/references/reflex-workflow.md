# Rust Ghost-Log Refinement to `proved` (Phase 6)

Load this reference only when a Rust spine is aiming for `impl: proved`. It adapts the ReFlex approach (Verus ghost-log refinement: Zhang et al., *ReFlex: Verifying Real-World Distributed Systems in Rust through Refinement*) to the `/spine` shape `step(state, event) -> (state', []Effect)`.

`proved` is the only label on the `impl` axis that says something about **every** execution of the real code. Everything below exists so that claim stays honest: the proof must be about the production logic, must not rest on unstated assumptions, and must be shown non-vacuous.

## 0. When to invoke (and when not to)

Enter Phase 6 only when all of these hold:
- The ledger is `FROZEN (eN)` and the item's `spec` axis is at least `mutant-tested` with **zero** surviving non-equivalent mutants (Phase 5 §3). The core refuses `impl: proved` below that.
- The item has `impl: itf-conformance` (all four bridge gates in [quint-workflow.md](./quint-workflow.md) §5). The core refuses `proved` without it (the bridge gate).
- The pure core is Rust, small enough to port to Verus, and its safety matters enough to pay for a proof (protocol safety, persistence ordering, authorization). Otherwise `DST/fuzzed` is the right ceiling: say so in the ledger rather than starting a proof you can't finish.

Never install Verus or a Rust toolchain yourself; ask the user first.

## 1. The six obligations

Each maps a ReFlex proof obligation onto the `/spine` boundary. All six are required; dropping one makes the theorem say less than it appears to.

1. **Protected ghost log and history.** The verified node owns ghost handles (`GLog` for its abstract action log, `GHist` for the message history) that only the verified code can extend. No `pub` mutator, no `external_body` that touches them.
2. **Complete bidirectional I/O match (`IOMatch`).** What the node actually sent and received equals what the ghost log says it did, in both directions:
   `sent_record == picks(log, sent_of)` and `recvd_record == picks(log, recv_of)`. One direction alone lets the code send messages the spec never authorized.
3. **Wrapped send and persistence interfaces.** The only path to the network or disk is through wrappers that require a certificate. In particular, a wire emission requires the persistence certificate for the state it reveals (for example, a `persist_change` commit before any broadcast). This is where host contracts (`H#`) about durability enter the proof.
4. **Permission before effect.** Before recording a write or a send, the code holds a `Perm` certified against the abstract spec action it implements. Effects without a matching spec step are unprovable, not silently allowed.
5. **Compaction and snapshot coupling.** Log compaction (`compact_log`) and snapshot restore are justified against the ghost history: the compacted state must equal replaying the dropped prefix. Unjustified compaction is the classic place a refinement proof quietly stops covering the real system.
6. **Composition to one top-level theorem.** Node-level lemmas compose into `theorem_exec_<crate>`, whose `requires` clauses mention **only** the ledger's host contracts (`H1`, `H2`, ...), never internal protocol state. If the theorem needs an assumption that isn't an `H#`, either add it to the ledger as a host contract (through `set_draft`, with the user) or prove it.

## 2. The human audit surface (`docs/spec/surface/`)

A proof is only as trustworthy as the parts a human must read to believe it. Keep that part small and in five files:

| File | What a reviewer checks |
|---|---|
| `spec.md` (abstract spec and proved properties) | The abstract state machine and the exact properties `theorem_exec_<crate>` establishes, each linked to its `P#`/`C#`. |
| `views.md` | Every mapping from concrete Rust types to ghost/spec types. A wrong view proves the wrong thing. |
| `host-contract.md` | Each `requires` of the top theorem, one row per `H#`, with the same promise and provider as the ledger's *Host & Shell Contracts* table. Generate it from `ledger.md` or diff it against it in CI: a mismatch fails the build. |
| `port-audit.md` | Every difference between the production crate and the Verus port, each marked logic-preserving with a reason. Any logic change means the proof is about different code: fix the port or the production crate. |
| `negative_controls.sh` | The four controls below. |

Report the size of this surface (lines a human must read versus total proof lines) in the evidence detail. It is the honest measure of how much trust the proof asks for.

## 3. Negative controls (all four must make Verus fail)

`negative_controls.sh` applies each mutation to a scratch copy of the verified crate, runs Verus, and exits non-zero if any mutation **verifies**:
1. **Unrecorded send:** a send that bypasses the ghost log.
2. **Wrong message:** a send whose payload differs from what the log authorizes.
3. **Uncertified segment:** persist or emit without the required certificate.
4. **Vacuity check:** `assert(false)` at the end of `theorem_exec_<crate>`. If this verifies, the theorem's preconditions are contradictory and it proves nothing.

## 4. Recording the evidence

```json
{"type": "set_evidence", "item_id": "P4", "axis": "impl", "label": "proved",
 "detail": "theorem=theorem_exec_notes_sync prover=verus-<version> negative_controls=4 surface=docs/spec/surface/ (audit 412/18,900 lines); cmd: verus --crate-type=lib src/lib.rs"}
```
The core parses `theorem=`, `prover=`, `negative_controls=` (at least 4), and `surface=` from `detail` and refuses `proved` without them. It can't check that the run really happened, only that you named everything a reviewer needs to repeat it. Record `proved` only after observing Verus succeed on the theorem **and** fail on all four controls.

`proved` covers the item's properties for the verified code under the listed host contracts. It says nothing about the host contracts themselves: those stay `(unchecked)` or name their own check in the ledger.

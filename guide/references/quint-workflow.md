# Quint Formalization & Mutation Workflow (Phase 5)

Load this reference when translating a frozen plain-English ledger (`docs/spec/ledger.md`) into an executable Quint spec (`docs/spec/spine.qnt`).

## 1. Model Structure
Mirror the spine boundary faithfully:
- Keep bounds explicit and small enough for fast simulation and model checking (e.g., `MAX_QUEUE`, `MAX_EPOCH`).
- Model every `event` from the spine as an explicit action, plus a hostile-environment step (clock skew/backwards, retries, failures, forged arguments where the spine acts as reference monitor).
- Define:
  - One invariant predicate per safety/bounded-liveness property (`inv_*`) and a combined `val inv = ...`.
  - One **witness** predicate per constraint (`wit_*`) proving the constraint is reachable and non-vacuous.

**Parametric, checker-tractable `step` (mandatory).** One `.qnt` file must work unchanged under `quint run` (simulation), `quint verify` (Apalache), and Veil `--synthesize-invariant`. Scripted specs only work under the first.
- `action step` is a `nondet` choice over **every** event, with arguments drawn from small bounded domains: `nondet n = 0.to(MAX_NODE).oneOf()`, enums for kinds. Never hardcode a scenario inside `step`.
- Ban `str`-keyed operation catalogues (`val OP_JOIN = "join"`, `if (op == OP_X) ...`) and scripted multi-step sub-arms ("first A, then B, then C" inside one branch). They multiply the state space for SMT, block cross-feature interleavings the checker should explore, and defeat `#updr`. Model operation kinds as a sum type or a bounded integer ID.
- Concrete regression stories (a past bug, a witness scenario) belong in named runs, not in `step`:
  ```quint
  run wit_revoked_peer_test = init.then(join(0)).then(revoke(0)).then(deliver(0, 1)).expect(not(accepted(0)))
  ```
  Run them with `quint test docs/spec/spine.qnt --match=_test`.
- Size check: if the spec grows past a few hundred lines, or `quint verify` times out at small `K`, look for scripted arms and string catalogues before raising bounds.

## 2. Run Real Verification (Never Simulate in Prose)
Run Quint directly against the model:
```sh
quint typecheck docs/spec/spine.qnt
quint run docs/spec/spine.qnt --invariant=inv --max-samples=2000 --max-steps=30 --seed=0x1
```
Check witnesses (and inspect witness hit frequency—very low hit rates, e.g. <5%, signal under-exercised paths that need targeted scenarios or bounded model checking):
```sh
quint run docs/spec/spine.qnt --invariant="not(wit_example)" --max-samples=1000 --max-steps=30 --seed=0x1
```
*(A witness is reached when `not(wit_*)` produces a violation trace.)*

Run bounded model checking (`quint verify`) and record the exact bound `K`. Never install Quint, Apalache, or a JDK yourself: `quint verify` downloads Apalache (a Java program, ~190 MB) into `~/.quint/` on first use, so if no `~/.quint/apalache-dist-*` exists yet, ask the user before that first run. Apalache needs Java 17+. Quint downloads Apalache itself, but doesn't find a JDK that isn't on `PATH` (for example Homebrew's keg-only `openjdk`), so set it for that one command only rather than changing the machine:
```sh
JAVA_HOME=/path/to/jdk-17+ PATH=$JAVA_HOME/bin:$PATH quint verify ...
```
Apalache writes `_apalache-out/` into the current directory: gitignore it. While a check runs, Quint's Apalache server listens on port 8822 on **all interfaces** (it has no bind-address option) and exits when the check ends. Keep a host firewall on, or run it on a trusted network.

## 3. Spec Mutation Testing (Best Adversary Source)
Write a small mutation script (e.g., `docs/spec/mutate.sh`) that injects single targeted bugs into a temporary copy of `spine.qnt` (dropping a guard, off-by-one bound, resetting age, skipping epoch check, allowing forged input) and runs `quint run`.

Strict mutation rules:
- **Count a mutant as killed ONLY on a real invariant violation or lost witness—never on a parse/type/runtime crash.** Stop and fix broken mutants.
- **Feed every surviving mutant back to the human as an adversary trace:**
  - If the behavior is bad → add a new invariant/constraint (`C#`), re-run, and confirm the mutant dies.
  - If the behavior is acceptable → record it explicitly as an equivalent-mutant **Freedom (`F#`)**.

## 4. Inductive Invariants (Optional, Unbounded Safety)
Bounded checking says "no violation within K steps." An inductive invariant says "no violation in any run, of any length": the invariant holds initially, and every step from *any* state satisfying it lands in a state satisfying it. Same toolchain, and a failure still produces a concrete trace.

**Scope (keep friction low):**
- Run this once, after mutation testing is clean. Never inside the adversary/audit loop.
- Only for **safety** properties whose target tier is `Quint` or `proved`. Skip liveness.
- It is agent work. Do not involve the user unless step 3 below applies.

**Try synthesis first (if the Veil container is available).** Quint 0.35.0's Veil backend can search for the helper lemmas itself (`#updr`, IC3/PDR-style; not an LLM). It lives in a sandbox image, built once from `references/veil/Dockerfile` (any Docker-compatible runtime; ~7.5 GB, ~10 min; `spine skill show references/veil/Dockerfile | docker build -t spine-veil:0.35.0 -`). The spec is piped in on stdin, so no folder is shared and the container has no network:
```sh
docker run -i --rm --network none --cap-drop ALL --security-opt no-new-privileges --memory 3g spine-veil:0.35.0 \
  sh -c 'mkdir w && cd w && cat > spine.qnt && quint verify spine.qnt --backend veil --synthesize-invariant inv' < docs/spec/spine.qnt
```
On success it prints each strengthening clause (`invariant [ic3_0] ...`) and a certified theorem ("kernel-checked, standard axioms only"). Copy the clauses into `ind_inv` as lemmas, then confirm with the Apalache check below so the result doesn't rest on one tool. If it fails or times out, fall back to the manual procedure. Limits: it only finds universal clauses over names, enumerations, and integers, and Veil's encoding doesn't cover all of Quint yet. Don't build or install the image without asking the user.

**Manual procedure:**
1. Write `ind_inv`. It **must begin by giving every state variable a range or value** (`x.in(0.to(MAX))`, `y == x`, `q.in(...)`), because Apalache uses it as the starting state for the step check. Without that it fails with "`x` is used before it is assigned". Then conjoin `inv` and any helper lemmas:
   ```quint
   val ind_inv = x.in(0.to(MAX)) and y.in(0.to(MAX)) and inv   // start here, add lemmas as needed
   ```
2. Check it (with the Java prefix from §2):
   ```sh
   quint verify docs/spec/spine.qnt --inductive-invariant=ind_inv --invariant=inv --out-itf=docs/spec/cti.itf.json
   ```
   This runs three checks: `init` implies `ind_inv`; one `step` from *any* state satisfying `ind_inv` stays in `ind_inv`; `ind_inv` implies `inv`. Ignore the "You may increase --max-steps" hint on success: it doesn't apply to an inductive check.
3. On failure, the output shows two states, `[State 0] → [State 1]`. State 0 is the **counterexample to induction (CTI)**. Example: with `ind_inv = x.in(0.to(100)) and y.in(0.to(100)) and y <= 10`, it reports `{x: 9, y: 10} → {x: 10, y: 11}`. That state is unreachable (the model keeps `y == x`), so the fix is the lemma `y == x`.
   - Usually that state is **unreachable** (for example a counter past its bound, or a message both pending and answered). Add a lemma that rules it out and re-check. This is pure modeling work; the user doesn't need to see it.
   - If the state **is** reachable, `inv` is wrong and bounded checking missed it. Stop, and turn it into an adversary trace for the user.
   - If ruling it out would add a **new behavioral rule** rather than describe one already in the model, that's a spec gap: send it to the user as a trace too.
4. **Timebox:** at most two strengthening rounds per property. If it still isn't inductive, keep the bounded result, record "not inductive after 2 rounds; bounded K=…", and move on. Never block the phase on this.

**Evidence:** an inductive success is recorded as `model-checked` with `detail` saying `inductive (unbounded)`, plus the exact command and the lemma list (and, when synthesized, the certified theorem name and "Lean kernel-checked, standard axioms"). It is not `proved`: it covers the Quint model with its fixed constants (`MAX_QUEUE`, etc.), not the implementation. Lemmas can't smuggle in false assumptions: a lemma that's false on some reachable state fails the `init` or `step` check itself.

## 5. Conformance Bridge to Implementation (Four Gates)
Once `spine.qnt` is clean, connect it to the pure-core `step(state, event) -> (state', []Effect)` implementation. A bridge that silently ignores what it can't map proves nothing, so the bridge has four gates. Only when all four hold does an item earn `impl: itf-conformance`.

### 5.1 Exhaustive adapter gate
The conformance driver maps Quint actions to implementation `Event`s and compares projected state and `Effect`s.
- **Zero wildcard arms** (`_ => {}`, `_ => unreachable!()`, `_ => Ok(())`) in any `match` over the domain `Event`, `Atom`, or `Effect` enums in the driver or its projection. Every variant is named.
- A variant the model deliberately doesn't cover is named in an explicit arm that **asserts it is a no-op on projected spine state**, and is listed in `OUTSIDE` or Taste Residue in the ledger. Adding a variant to the code must then fail to compile until someone decides where it goes. If it changes spine state, that is drift: raise a `drift` trace (SKILL.md, "Evolving a Frozen Spec").
- Check it mechanically (for example `rg -n '_ =>' <driver files>` must return nothing, or a `#![deny(clippy::wildcard_enum_match_arm)]` on the driver module).

### 5.2 Per-witness and multi-seed ITF corpus
- Harvest **one ITF trace per `wit_*`** so every constraint's witness scenario is replayed against the code:
  ```sh
  quint run docs/spec/spine.qnt --invariant="not(wit_X)" --max-samples=1000 --max-steps=30 --seed=0x1 --out-itf=docs/spec/traces/wit_X.itf.json
  ```
  A witness that produces no trace is a lost witness: fix the model before going on.
- Add a deterministic multi-seed batch: a loop over a committed list of fixed seeds, one `quint run --seed=<s> --out-itf=docs/spec/traces/seed_<s>.itf.json` each. Replay the whole corpus in CI. Commit the seed list, not just the traces, so the corpus can be regenerated.

### 5.3 Reverse trace validation (Impl/DST → Spec)
Forward replay only checks behaviors the model already generates. Also check the other direction:
- Have the implementation DST harness export concrete transitions `(state, event, state', effects)` (projected to spine state).
- Check each against the model: either an abstraction function plus a step oracle written in the harness language, or by feeding them to Quint as a one-step check (`init` pinned to the projected `state`, `step` constrained to `event`, invariant asserting the projected `state'` and `effects`).
- A concrete transition the model can't take is a **drift** finding: an unmodeled state family or effect. It fails the build; it is never filtered out.
- Also feed hostile DST events to both model and code and assert *"model rejects ⇒ code rejects with state unchanged."*

### 5.4 DST witness parity and bridge negative controls
- **Witness parity:** for every `wit_*` in the model, the implementation DST harness keeps a matching non-vacuity counter and asserts `wit_X_hits > 0` at the end of the run. A constraint that the hostile simulation never exercises is not DST-tested, whatever the seed count.
- **Bridge negative controls:** at least 3 scripted mutations of the *bridge or the code*, each of which must make `cargo test` (or equivalent) fail. For example:
  1. Drop the WAL persist before a network send (violates the persist-before-send host contract).
  2. Corrupt one field in the adapter's projection.
  3. Emit an unmodeled effect from `step`.
  Keep them as a script (`docs/spec/bridge_negative_controls.sh`) that applies each mutation to a scratch copy, runs the tests, and fails if any mutation *passes*. A bridge that no negative control can break is vacuous.

### Evidence from the bridge
`set_evidence` with `axis: "impl"`, `label: "itf-conformance"`, and `detail` naming the replay command, the trace count (per-witness + seeds), the reverse-validation transition count, and the negative-control results (`3/3 failed as expected`). The core refuses `itf-conformance` for an item with no Quint model, and refuses `impl: DST/fuzzed` or `proved` for an item that has a model but hasn't reached `itf-conformance` against it (the **bridge gate**).

## 6. Honest Evidence Update
Evidence has two axes; record each with `set_evidence` and its `axis`:
- `spec` (the model): `quint-simulated` (§2 runs), `mutant-tested` (§3, kill ratio), `model-checked` (bounded `K` or inductive, §2/§4).
- `impl` (the code): `unit-tested`, `itf-conformance` (§5, all four gates), `DST/fuzzed` (seeded hostile simulation with witness parity), `proved` (Phase 6, [reflex-workflow.md](./reflex-workflow.md)).

Put the exact tool, command, seed, sample count, step bound `K` (or "inductive, unbounded" plus lemmas), mutant kill ratio, trace counts, and negative-control results in `detail`. Never upgrade a label without observing the command output. Recording one axis never changes the other: `impl: DST/fuzzed` doesn't erase `spec: model-checked`.

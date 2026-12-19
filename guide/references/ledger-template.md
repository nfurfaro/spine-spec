# Ledger Template (`docs/spec/ledger.md`)

Shared with anything else that records decisions here (other tools, or by hand). Keep entries crisp, numbered, and append-oriented (mark superseded items rather than silently deleting them).

```markdown
# Spec Ledger: <Project / Subsystem>

Status: **DRAFT** | **FROZEN (eN)**
Evidence ceiling: spec=`chat-elicited` | `quint-simulated` | `mutant-tested` | `model-checked` · impl=`none` | `unit-tested` | `itf-conformance` | `DST/fuzzed` | `proved`

## Spine Boundary
```text
CORE    pure step(state, event) -> (state', []Effect)
  state   ...
  events  ...   (tag nondeterministic/external inputs)
  effects ...
OUTSIDE clocks, RNG, disk, network, UI, untrusted callers/fill code
```

## Host & Shell Contracts (Trusted Boundary)
Only when the core relies on something in OUTSIDE. Omit the section otherwise.
| ID | Promise (the core relies on this) | Provider | Check |
|---|---|---|---|
| H1 | No frame is sent before its delta is durably on disk | shell function that owns persist + send | lint + negative control, or (unchecked) |

## Decisions
| ID | Subject | Chosen | Over | Reason | Flip condition | Scope |
|---|---|---|---|---|---|---|
| D1 | ... | ... | ... | correctness | ... | ... |

## Properties
| ID | Property (plain English) | Target tier | Spec | Impl |
|---|---|---|---|---|
| P1 | ... | DST / Quint / proved | chat-elicited | none |

## Constraints
| ID | Constraint | Witness (minimal trace) | Spec | Impl |
|---|---|---|---|---|
| C1 | ... | ... | chat-elicited | none |

## Freedoms (Explicit Allow-List)
- **F1:** ... (deliberately permitted; not an oversight)

## Missing Concepts Surfaced
- **M1:** ... → resolved in `state` / `C#` (or open)

## Taste Residue (Explicitly Unformalized)
- ...

## Hostile-World Fault Model (for DST & Adversary)
- Clock jumps or moves backwards
- Duplicate, reordered, or forged events
- Partial or failed persistence
- Hung or stale-epoch external peers
```

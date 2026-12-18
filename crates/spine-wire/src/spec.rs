//! The command reference (`spine api list|describe`) and the single source of each command's
//! top-level fields: the parsers reject any field not listed here, so the reference can't drift
//! from what is accepted. Nested shapes are described in `doc`.

use serde_json::{Value, json};
use spine_core::Actor;

/// Every command type, in reference order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CommandType {
    SetDraft,
    PushTrace,
    RuleTrace,
    RecordItem,
    ResolveTrace,
    ResolveMissing,
    RetireItem,
    SetEvidence,
    SetPhase,
    SendMessage,
    ClaimMessages,
    ReplyMessage,
}

impl CommandType {
    pub const ALL: [CommandType; 12] = [
        CommandType::SetDraft,
        CommandType::PushTrace,
        CommandType::RuleTrace,
        CommandType::RecordItem,
        CommandType::ResolveTrace,
        CommandType::ResolveMissing,
        CommandType::RetireItem,
        CommandType::SetEvidence,
        CommandType::SetPhase,
        CommandType::SendMessage,
        CommandType::ClaimMessages,
        CommandType::ReplyMessage,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            CommandType::SetDraft => "set_draft",
            CommandType::PushTrace => "push_trace",
            CommandType::RuleTrace => "rule_trace",
            CommandType::RecordItem => "record_item",
            CommandType::ResolveTrace => "resolve_trace",
            CommandType::ResolveMissing => "resolve_missing",
            CommandType::RetireItem => "retire_item",
            CommandType::SetEvidence => "set_evidence",
            CommandType::SetPhase => "set_phase",
            CommandType::SendMessage => "send_message",
            CommandType::ClaimMessages => "claim_messages",
            CommandType::ReplyMessage => "reply_message",
        }
    }

    pub fn parse(s: &str) -> Option<CommandType> {
        CommandType::ALL.into_iter().find(|t| t.as_str() == s)
    }

    /// Who may issue it: the browser (user) or the agent.
    pub fn actor(self) -> Actor {
        match self {
            CommandType::RuleTrace | CommandType::SendMessage => Actor::User,
            CommandType::SetDraft
            | CommandType::PushTrace
            | CommandType::RecordItem
            | CommandType::ResolveTrace
            | CommandType::ResolveMissing
            | CommandType::RetireItem
            | CommandType::SetEvidence
            | CommandType::SetPhase
            | CommandType::ClaimMessages
            | CommandType::ReplyMessage => Actor::Agent,
        }
    }

    /// Its reference entry.
    pub fn spec(self) -> &'static CommandSpec {
        let i = match self {
            CommandType::SetDraft => 0,
            CommandType::PushTrace => 1,
            CommandType::RuleTrace => 2,
            CommandType::RecordItem => 3,
            CommandType::ResolveTrace => 4,
            CommandType::ResolveMissing => 5,
            CommandType::RetireItem => 6,
            CommandType::SetEvidence => 7,
            CommandType::SetPhase => 8,
            CommandType::SendMessage => 9,
            CommandType::ClaimMessages => 10,
            CommandType::ReplyMessage => 11,
        };
        &COMMAND_SPECS[i]
    }

    /// `("type",) + field names`: the top-level keys a command of this type may carry.
    pub fn allowed_fields(self) -> Vec<&'static str> {
        let mut out = vec!["type"];
        out.extend(self.spec().fields.iter().map(|f| f.name));
        out
    }
}

#[derive(Debug)]
pub struct FieldSpec {
    pub name: &'static str,
    pub ty: &'static str,
    pub required: bool,
    pub doc: &'static str,
}

#[derive(Debug)]
pub struct CommandSpec {
    pub ty: CommandType,
    /// "agent" or "user" (the browser).
    pub actor: &'static str,
    pub phases: &'static str,
    pub summary: &'static str,
    pub fields: &'static [FieldSpec],
}

const fn f(name: &'static str, ty: &'static str, required: bool, doc: &'static str) -> FieldSpec {
    FieldSpec {
        name,
        ty,
        required,
        doc,
    }
}

/// The reference, in `api list` order.
pub static COMMAND_SPECS: [CommandSpec; 12] = [
    CommandSpec {
        ty: CommandType::SetDraft,
        actor: "agent",
        phases: "seed, adversary, audit",
        summary: "Replace the whole draft. Properties are ranked most important first; pass an existing P# id to keep it \
                  (rewording resets its evidence), omit id for a new one; an existing property left out is retired.",
        fields: &[
            f("title", "string", true, "spec title, at most 300 chars"),
            f(
                "boundary",
                "object",
                true,
                "{state, events, effects, outside}: all four strings; tag external inputs in events",
            ),
            f(
                "properties",
                "array",
                true,
                "non-empty, ranked: [{id?: P#, text, target_tier?}]",
            ),
            f(
                "taste",
                "array",
                false,
                "strings: aspects deliberately left unformalized",
            ),
            f(
                "fault_model",
                "array",
                false,
                "strings; defaults to the four hostile-world faults",
            ),
            f(
                "host_contracts",
                "array",
                false,
                "[{id: H#, promise, provider, check?}]; replaced wholesale",
            ),
        ],
    },
    CommandSpec {
        ty: CommandType::PushTrace,
        actor: "agent",
        phases: "adversary, audit (no trace live)",
        summary: "Show the user one scenario. 2-6 steps, 2-4 options, at most one recommended \
                  and it must be first; plain language only. The UI adds a free-text option itself.",
        fields: &[
            f(
                "lens",
                "string",
                true,
                "hostile_world | liveness | attacker | edge_case | conflict | audit | mutant | drift",
            ),
            f("title", "string", true, "the scenario in one line"),
            f("steps", "array", true, "2-6 strings"),
            f("expected", "string", true, "what the user probably expects"),
            f("actual", "string", true, "what the current rules do"),
            f(
                "options",
                "array",
                true,
                "[{text, ruling: never | fine | depends, recommended?: bool}]",
            ),
            f(
                "conflict_with",
                "array",
                false,
                "item ids this touches; required non-empty for lens conflict",
            ),
        ],
    },
    CommandSpec {
        ty: CommandType::RuleTrace,
        actor: "user",
        phases: "while the trace is open",
        summary: "The user's ruling on the live trace (sent by the browser; idempotent per client_msg_id).",
        fields: &[
            f("trace_id", "string", true, "T#"),
            f(
                "option_index",
                "integer|null",
                true,
                "chosen option, or null for free text",
            ),
            f("text", "string", false, "free text or extra context"),
            f(
                "client_msg_id",
                "string",
                true,
                "8-64 chars [A-Za-z0-9_-]; retries with the same id are no-ops",
            ),
        ],
    },
    CommandSpec {
        ty: CommandType::RecordItem,
        actor: "agent",
        phases: "adversary, audit",
        summary: "Record a constraint (C), freedom (F), missing concept (M) or decision (D). supersedes is the only way to change an earlier item.",
        fields: &[
            f("kind", "string", true, "C | F | M | D"),
            f("text", "string", true, "the item in plain English"),
            f(
                "witness",
                "string",
                false,
                "required for C: the minimal trace that shows it matters",
            ),
            f("trace_id", "string", false, "the ruled trace it came from"),
            f("supersedes", "array", false, "active item ids it replaces"),
            f(
                "fields",
                "object",
                false,
                "required for D: {subject, chosen, over?, reason?, flip_condition?, scope?}",
            ),
        ],
    },
    CommandSpec {
        ty: CommandType::ResolveTrace,
        actor: "agent",
        phases: "after the trace is ruled",
        summary: "Close a ruled trace, naming the items it produced or a note saying why none.",
        fields: &[
            f("trace_id", "string", true, "T#"),
            f("items", "array", false, "item ids produced"),
            f("note", "string", false, "required when items is empty"),
        ],
    },
    CommandSpec {
        ty: CommandType::ResolveMissing,
        actor: "agent",
        phases: "any",
        summary: "Mark a missing concept (M#) resolved.",
        fields: &[
            f("item_id", "string", true, "M#"),
            f("resolution", "string", true, "how the state now covers it"),
        ],
    },
    CommandSpec {
        ty: CommandType::RetireItem,
        actor: "agent",
        phases: "adversary, audit",
        summary: "Retire an item without replacing it (items are never deleted).",
        fields: &[
            f("item_id", "string", true, "item id"),
            f("reason", "string", true, "why, e.g. redundant with C2"),
        ],
    },
    CommandSpec {
        ty: CommandType::SetEvidence,
        actor: "agent",
        phases: "any",
        summary: "Record evidence on one axis of a property or constraint. Above an axis floor, detail must hold the exact \
                  command, seed, bound or theorem observed; impl: proved needs theorem=, prover=, negative_controls= (4+), surface=.",
        fields: &[
            f("item_id", "string", true, "P# or C#"),
            f("axis", "string", true, "spec | impl"),
            f(
                "label",
                "string",
                true,
                "spec: chat-elicited < quint-simulated < mutant-tested < model-checked; \
                 impl: none < unit-tested < itf-conformance < DST/fuzzed < proved",
            ),
            f(
                "detail",
                "string",
                false,
                "required above the floor: what you ran and observed",
            ),
        ],
    },
    CommandSpec {
        ty: CommandType::SetPhase,
        actor: "agent",
        phases: "see allowed_phases in status",
        summary: "Move phase: seed->adversary; adversary->audit; audit->adversary|persist; persist->adversary|quint; quint->adversary|persist. \
                  audit->persist freezes the spec and bumps the epoch.",
        fields: &[f(
            "to",
            "string",
            true,
            "seed | adversary | audit | persist | quint",
        )],
    },
    CommandSpec {
        ty: CommandType::SendMessage,
        actor: "user",
        phases: "any",
        summary: "A challenge, proposal or phase request from the browser (rulings use rule_trace).",
        fields: &[
            f(
                "kind",
                "string",
                true,
                "challenge | proposal | phase_request",
            ),
            f(
                "ref",
                "string",
                false,
                "item id, T#, 'draft', or (phase_request, required) the target phase",
            ),
            f("text", "string", false, "required except for phase_request"),
            f("client_msg_id", "string", true, "8-64 chars [A-Za-z0-9_-]"),
        ],
    },
    CommandSpec {
        ty: CommandType::ClaimMessages,
        actor: "agent",
        phases: "any",
        summary: "Claim every pending message (prefer `spine.py inbox --claim`, which prints full context).",
        fields: &[],
    },
    CommandSpec {
        ty: CommandType::ReplyMessage,
        actor: "agent",
        phases: "any",
        summary: "Answer a claimed challenge, proposal or phase request in words. Rulings are answered by resolve_trace instead.",
        fields: &[
            f("seq", "integer", true, "the message's seq"),
            f("text", "string", true, "the reply"),
        ],
    },
];

impl CommandSpec {
    /// A valid example command.
    pub fn example(&self) -> Value {
        match self.ty {
            CommandType::SetDraft => json!({
                "type": "set_draft", "title": "Offline notes sync",
                "boundary": {"state": "notes by id, version vector", "events": "edit, sync [ext], delete",
                             "effects": "persist, push", "outside": "clock, network, disk"},
                "properties": [{"text": "No acknowledged edit is lost", "target_tier": "Quint"}],
                "taste": ["How conflicts look"]}),
            CommandType::PushTrace => json!({
                "type": "push_trace", "lens": "hostile_world",
                "title": "The laptop thinks it is two hours later than the phone",
                "steps": ["Ana fixes a typo on her phone.", "Her offline laptop's clock is two hours fast.",
                          "She deletes the line on the laptop; both reconnect."],
                "expected": "The edit she made last wins.", "actual": "Whichever device claims the later time wins.",
                "options": [{"text": "Never let a device clock decide", "ruling": "never", "recommended": true},
                            {"text": "That's fine", "ruling": "fine"},
                            {"text": "It depends on who edited", "ruling": "depends"}],
                "conflict_with": []}),
            CommandType::RuleTrace => json!({
                "type": "rule_trace", "trace_id": "T1", "option_index": 0, "text": "", "client_msg_id": "rule-0001"}),
            CommandType::RecordItem => json!({
                "type": "record_item", "kind": "C", "text": "A device clock never decides which edit wins.",
                "witness": "phone edit, fast laptop clock, both reconnect", "trace_id": "T1", "supersedes": []}),
            CommandType::ResolveTrace => {
                json!({"type": "resolve_trace", "trace_id": "T1", "items": ["C1"], "note": ""})
            }
            CommandType::ResolveMissing => json!({
                "type": "resolve_missing", "item_id": "M1", "resolution": "added 'offline since' to state"}),
            CommandType::RetireItem => json!({
                "type": "retire_item", "item_id": "C4", "reason": "redundant with C2: removing it changes no witness"}),
            CommandType::SetEvidence => json!({
                "type": "set_evidence", "item_id": "C1", "axis": "spec", "label": "quint-simulated",
                "detail": "quint run docs/spec/spine.qnt --invariant=inv --max-samples=2000 --max-steps=30 --seed=0x1"}),
            CommandType::SetPhase => json!({"type": "set_phase", "to": "adversary"}),
            CommandType::SendMessage => json!({
                "type": "send_message", "kind": "challenge", "ref": "C1",
                "text": "What about a clock that steps back?", "client_msg_id": "chal-0001"}),
            CommandType::ClaimMessages => json!({"type": "claim_messages"}),
            CommandType::ReplyMessage => json!({
                "type": "reply_message", "seq": 2, "text": "Covered by C1: a clock stepping back is still a device clock."}),
        }
    }
}

/// `api describe <type>`: the full reference entry as JSON (key order as printed).
pub fn command_spec_json(spec: &CommandSpec) -> Value {
    let fields: Vec<Value> = spec
        .fields
        .iter()
        .map(|f| json!({"name": f.name, "type": f.ty, "required": f.required, "doc": f.doc}))
        .collect();
    json!({
        "type": spec.ty.as_str(),
        "actor": spec.actor,
        "phases": spec.phases,
        "summary": spec.summary,
        "fields": fields,
        "example": spec.example(),
    })
}

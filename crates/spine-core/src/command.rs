//! Commands: the closed set of inputs to [`crate::apply`]. Each is built once, by the wire parser,
//! from untrusted JSON; the core only ever sees these typed values.

use crate::types::{
    Actor, HostId, ImplLabel, ItemId, Lens, Phase, RulingKind, SpecLabel, TraceId, V1Label,
};

/// The draft's boundary: state, events, effects, and what lies outside the core.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct Boundary {
    pub state: String,
    pub events: String,
    pub effects: String,
    pub outside: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PropertySpec {
    /// An existing `P#` to keep, or `None` for a new property.
    pub id: Option<ItemId>,
    pub text: String,
    pub target_tier: String,
}

/// Something the pure core relies on that only the shell or host can establish.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HostContract {
    /// Chosen by the agent and stable across drafts.
    pub id: HostId,
    /// What is promised, in plain words.
    pub promise: String,
    /// Who establishes it (shell function, runtime, OS, peer).
    pub provider: String,
    /// How it is checked; empty means unchecked.
    pub check: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SetDraft {
    pub title: String,
    pub boundary: Boundary,
    pub properties: Vec<PropertySpec>,
    pub taste: Vec<String>,
    pub fault_model: Vec<String>,
    pub host_contracts: Vec<HostContract>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OptionSpec {
    pub text: String,
    pub ruling: RulingKind,
    pub recommended: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PushTrace {
    pub lens: Lens,
    pub title: String,
    pub steps: Vec<String>,
    pub expected: String,
    pub actual: String,
    pub options: Vec<OptionSpec>,
    pub conflict_with: Vec<ItemId>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RuleTrace {
    pub trace_id: TraceId,
    /// 0-based; `None` means a free-text ruling. Always below `MAX_OPTIONS`.
    pub option_index: Option<u8>,
    pub text: String,
    pub client_msg_id: String,
}

/// The six fields of a decision record, in ledger column order.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct DecisionFields {
    pub subject: String,
    pub chosen: String,
    pub over: String,
    pub reason: String,
    pub flip_condition: String,
    pub scope: String,
}

/// What `record_item` records. Properties come from `set_draft`, so they are not representable here.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RecordKind {
    Constraint,
    Freedom,
    Missing,
    Decision(DecisionFields),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecordItem {
    pub kind: RecordKind,
    pub text: String,
    pub witness: String,
    pub trace_id: Option<TraceId>,
    pub supersedes: Vec<ItemId>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolveTrace {
    pub trace_id: TraceId,
    pub items: Vec<ItemId>,
    pub note: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolveMissing {
    pub item_id: ItemId,
    pub resolution: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RetireItem {
    pub item_id: ItemId,
    pub reason: String,
}

/// Which ladder a `set_evidence` moves, and to what.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EvidenceTarget {
    /// A schema-1 entry: one ladder, routed to the axis each label belongs to, without gates.
    V1(V1Label),
    Spec(SpecLabel),
    Impl(ImplLabel),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SetEvidence {
    pub item_id: ItemId,
    pub target: EvidenceTarget,
    pub detail: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SetPhase {
    pub to: Phase,
}

/// What a browser message is about (rulings use `rule_trace` instead).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SubjectRef {
    Draft,
    Trace(TraceId),
    Item(ItemId),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SendKind {
    Challenge(Option<SubjectRef>),
    Proposal(Option<SubjectRef>),
    PhaseRequest(Phase),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SendMessage {
    pub kind: SendKind,
    pub text: String,
    pub client_msg_id: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReplyMessage {
    pub seq: u64,
    pub text: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Command {
    SetDraft(SetDraft),
    PushTrace(PushTrace),
    RuleTrace(RuleTrace),
    RecordItem(RecordItem),
    ResolveTrace(ResolveTrace),
    ResolveMissing(ResolveMissing),
    RetireItem(RetireItem),
    SetEvidence(SetEvidence),
    SetPhase(SetPhase),
    SendMessage(SendMessage),
    ClaimMessages,
    ReplyMessage(ReplyMessage),
}

impl Command {
    /// Who may issue this command: the browser (user) or the agent.
    pub fn actor(&self) -> Actor {
        match self {
            Command::RuleTrace(_) | Command::SendMessage(_) => Actor::User,
            Command::SetDraft(_)
            | Command::PushTrace(_)
            | Command::RecordItem(_)
            | Command::ResolveTrace(_)
            | Command::ResolveMissing(_)
            | Command::RetireItem(_)
            | Command::SetEvidence(_)
            | Command::SetPhase(_)
            | Command::ClaimMessages
            | Command::ReplyMessage(_) => Actor::Agent,
        }
    }

    /// Agent work proves a claim's holder is alive, so it renews every lease. A bare claim
    /// doesn't: otherwise a fresh agent checking the inbox would renew the lease of the dead one
    /// it is trying to replace.
    pub fn renews_leases(&self) -> bool {
        match self {
            Command::RuleTrace(_) | Command::SendMessage(_) | Command::ClaimMessages => false,
            Command::SetDraft(_)
            | Command::PushTrace(_)
            | Command::RecordItem(_)
            | Command::ResolveTrace(_)
            | Command::ResolveMissing(_)
            | Command::RetireItem(_)
            | Command::SetEvidence(_)
            | Command::SetPhase(_)
            | Command::ReplyMessage(_) => true,
        }
    }
}

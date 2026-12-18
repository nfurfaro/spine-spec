//! State: rebuilt by replaying the log, never stored. Collections are `Vec`s searched with plain
//! loops (sizes are bounded by the parse limits), so a Verus proof can reason about them directly.

use crate::command::{Boundary, DecisionFields, HostContract, OptionSpec};
use crate::types::{
    ImplLabel, ItemId, ItemKind, Lens, MessageKind, MessageRef, MessageStatus, Phase, RulingKind,
    SpecLabel, Timestamp, TraceId, V1Label,
};
use core::fmt;

/// The four hostile-world faults a fresh draft assumes.
pub const DEFAULT_FAULT_MODEL: [&str; 4] = [
    "Clock jumps or moves backwards",
    "Duplicate, reordered, or forged events",
    "Partial or failed persistence",
    "Hung or stale-epoch external peers",
];

/// Item lifecycle: active -> superseded | retired (append-only; never deleted).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ItemStatus {
    Active,
    Superseded { by: ItemId },
    Retired { reason: String },
}

impl ItemStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            ItemStatus::Active => "active",
            ItemStatus::Superseded { .. } => "superseded",
            ItemStatus::Retired { .. } => "retired",
        }
    }

    pub fn is_active(&self) -> bool {
        match self {
            ItemStatus::Active => true,
            ItemStatus::Superseded { .. } | ItemStatus::Retired { .. } => false,
        }
    }
}

impl fmt::Display for ItemStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Item {
    /// The id also carries the kind.
    pub id: ItemId,
    pub text: String,
    pub created_at: Timestamp,
    pub witness: String,
    pub origin_trace: Option<TraceId>,
    pub target_tier: String,
    pub spec_evidence: SpecLabel,
    pub spec_detail: String,
    pub impl_evidence: ImplLabel,
    pub impl_detail: String,
    /// The schema-1 single-ladder label, mirrored with its old semantics. Used only to recognise a
    /// ledger.md written by the schema-1 renderer as stale rather than foreign. Never shown.
    pub v1_evidence: V1Label,
    pub status: ItemStatus,
    /// Missing concepts only; empty while open.
    pub resolution: String,
    /// Decisions only.
    pub fields: Option<DecisionFields>,
}

impl Item {
    pub fn kind(&self) -> ItemKind {
        self.id.kind
    }

    /// Properties and constraints carry evidence; other kinds stay at both floors.
    pub fn is_graded(&self) -> bool {
        match self.id.kind {
            ItemKind::Property | ItemKind::Constraint => true,
            ItemKind::Freedom | ItemKind::Missing | ItemKind::Decision => false,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Ruling {
    pub option_index: Option<u8>,
    pub kind: RulingKind,
    pub text: String,
    pub at: Timestamp,
    pub message_seq: u64,
}

/// Trace lifecycle: open -> ruled -> resolved. A ruling exists exactly when the trace is not open.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TraceState {
    Open,
    Ruled(Ruling),
    Resolved {
        ruling: Ruling,
        items: Vec<ItemId>,
        note: String,
    },
}

impl TraceState {
    pub fn as_str(&self) -> &'static str {
        match self {
            TraceState::Open => "open",
            TraceState::Ruled(_) => "ruled",
            TraceState::Resolved { .. } => "resolved",
        }
    }

    pub fn ruling(&self) -> Option<&Ruling> {
        match self {
            TraceState::Open => None,
            TraceState::Ruled(r) | TraceState::Resolved { ruling: r, .. } => Some(r),
        }
    }

    /// Open or ruled: at most one trace is live at a time.
    pub fn is_live(&self) -> bool {
        match self {
            TraceState::Open | TraceState::Ruled(_) => true,
            TraceState::Resolved { .. } => false,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Trace {
    pub id: TraceId,
    pub lens: Lens,
    pub title: String,
    pub steps: Vec<String>,
    pub expected: String,
    pub actual: String,
    pub options: Vec<OptionSpec>,
    pub conflict_with: Vec<ItemId>,
    pub created_at: Timestamp,
    pub status: TraceState,
}

/// The latest claim of a message. `count > 1` means an earlier claim's lease lapsed and it was
/// claimed again.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Claim {
    pub at: Timestamp,
    pub count: u32,
}

/// Message lifecycle: pending -> claimed -> answered (rulings answer when their trace resolves);
/// claimed -> claimed when a lapsed lease is reclaimed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Message {
    pub seq: u64,
    pub kind: MessageKind,
    pub ref_: Option<MessageRef>,
    pub text: String,
    pub client_msg_id: String,
    pub created_at: Timestamp,
    pub status: MessageStatus,
    pub reply: String,
    /// Set by the latest claim; `None` while never claimed.
    pub claim: Option<Claim>,
}

/// Id counters, one per prefix. Each equals the number of things ever created with that prefix.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct Counters {
    pub p: u32,
    pub c: u32,
    pub f: u32,
    pub m: u32,
    pub d: u32,
    pub t: u32,
    pub msg: u64,
}

impl Counters {
    pub fn for_kind(&self, kind: ItemKind) -> u32 {
        match kind {
            ItemKind::Property => self.p,
            ItemKind::Constraint => self.c,
            ItemKind::Freedom => self.f,
            ItemKind::Missing => self.m,
            ItemKind::Decision => self.d,
        }
    }

    pub(crate) fn slot(&mut self, kind: ItemKind) -> &mut u32 {
        match kind {
            ItemKind::Property => &mut self.p,
            ItemKind::Constraint => &mut self.c,
            ItemKind::Freedom => &mut self.f,
            ItemKind::Missing => &mut self.m,
            ItemKind::Decision => &mut self.d,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct State {
    pub phase: Phase,
    pub title: String,
    pub boundary: Boundary,
    pub property_order: Vec<ItemId>,
    pub taste: Vec<String>,
    pub fault_model: Vec<String>,
    pub host_contracts: Vec<HostContract>,
    /// In creation order.
    pub items: Vec<Item>,
    /// In creation order.
    pub traces: Vec<Trace>,
    /// In seq order.
    pub messages: Vec<Message>,
    pub counters: Counters,
    pub freeze_epoch: u32,
    pub log_len: u64,
    /// The latest accepted agent command other than a claim (renews every lease).
    pub last_agent_at: Option<Timestamp>,
}

impl Default for State {
    fn default() -> Self {
        State::new()
    }
}

impl State {
    /// The state of an empty log.
    pub fn new() -> State {
        let mut fault_model = Vec::new();
        for f in DEFAULT_FAULT_MODEL {
            fault_model.push(f.to_string());
        }
        State {
            phase: Phase::Seed,
            title: String::new(),
            boundary: Boundary::default(),
            property_order: Vec::new(),
            taste: Vec::new(),
            fault_model,
            host_contracts: Vec::new(),
            items: Vec::new(),
            traces: Vec::new(),
            messages: Vec::new(),
            counters: Counters::default(),
            freeze_epoch: 0,
            log_len: 0,
            last_agent_at: None,
        }
    }

    pub fn item(&self, id: &ItemId) -> Option<&Item> {
        let mut i = 0;
        while i < self.items.len() {
            if let Some(item) = self.items.get(i) {
                if item.id == *id {
                    return Some(item);
                }
            }
            i += 1;
        }
        None
    }

    pub fn trace(&self, id: &TraceId) -> Option<&Trace> {
        let mut i = 0;
        while i < self.traces.len() {
            if let Some(t) = self.traces.get(i) {
                if t.id == *id {
                    return Some(t);
                }
            }
            i += 1;
        }
        None
    }

    pub fn message(&self, seq: u64) -> Option<&Message> {
        let mut i = 0;
        while i < self.messages.len() {
            if let Some(m) = self.messages.get(i) {
                if m.seq == seq {
                    return Some(m);
                }
            }
            i += 1;
        }
        None
    }

    /// The trace that is open or ruled, if any. `check_invariants` guarantees there is at most one.
    pub fn current_trace(&self) -> Option<&Trace> {
        let mut i = 0;
        while i < self.traces.len() {
            if let Some(t) = self.traces.get(i) {
                if t.status.is_live() {
                    return Some(t);
                }
            }
            i += 1;
        }
        None
    }
}

/// What an accepted command produced.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct Outcome {
    /// Ids the core assigned (also recorded in the log entry and checked on replay).
    pub assigned: Vec<Assigned>,
    /// New pending messages the agent must see.
    pub wake_seqs: Vec<u64>,
    pub claimed: Vec<u64>,
    /// An idempotent retry of a `client_msg_id`: nothing changed, do not persist.
    pub duplicate: bool,
}

/// An id assigned by the core, as the log writes it (`P1`, `T2`, `msg3`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Assigned {
    Item(ItemId),
    Trace(TraceId),
    Message(u64),
}

impl fmt::Display for Assigned {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Assigned::Item(i) => i.fmt(f),
            Assigned::Trace(t) => t.fmt(f),
            Assigned::Message(s) => write!(f, "msg{s}"),
        }
    }
}

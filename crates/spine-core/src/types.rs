//! Closed enums, typed ids and timestamps.
//!
//! Every enum is matched exhaustively (no wildcard arms) so adding a variant forces every rule
//! that depends on it to be revisited.

use core::fmt;

/// A moment as the log records it: the exact ISO-8601 text (kept verbatim, it is what the log and
/// the view show) and its Unix seconds (what lease arithmetic uses). Built only by the wire layer,
/// which parses the text; the core never reads a clock.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Timestamp {
    pub iso: String,
    pub epoch: i64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Actor {
    User,
    Agent,
}

impl Actor {
    pub fn as_str(self) -> &'static str {
        match self {
            Actor::User => "user",
            Actor::Agent => "agent",
        }
    }

    pub fn parse(s: &str) -> Option<Actor> {
        match s {
            "user" => Some(Actor::User),
            "agent" => Some(Actor::Agent),
            _ => None,
        }
    }
}

/// Phase: seed -> adversary <-> audit -> persist <-> quint (findings re-open adversary).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    Seed,
    Adversary,
    Audit,
    Persist,
    Quint,
}

impl Phase {
    pub const ALL: [Phase; 5] = [
        Phase::Seed,
        Phase::Adversary,
        Phase::Audit,
        Phase::Persist,
        Phase::Quint,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Phase::Seed => "seed",
            Phase::Adversary => "adversary",
            Phase::Audit => "audit",
            Phase::Persist => "persist",
            Phase::Quint => "quint",
        }
    }

    pub fn parse(s: &str) -> Option<Phase> {
        match s {
            "seed" => Some(Phase::Seed),
            "adversary" => Some(Phase::Adversary),
            "audit" => Some(Phase::Audit),
            "persist" => Some(Phase::Persist),
            "quint" => Some(Phase::Quint),
            _ => None,
        }
    }

    /// The phase transition relation.
    pub fn can_move_to(self, to: Phase) -> bool {
        match self {
            Phase::Seed => to == Phase::Adversary,
            Phase::Adversary => to == Phase::Audit,
            Phase::Audit => to == Phase::Adversary || to == Phase::Persist,
            Phase::Persist => to == Phase::Adversary || to == Phase::Quint,
            Phase::Quint => to == Phase::Adversary || to == Phase::Persist,
        }
    }

    /// Phases in which traces are shown and ledger items recorded or retired.
    pub fn shows_traces(self) -> bool {
        match self {
            Phase::Adversary | Phase::Audit => true,
            Phase::Seed | Phase::Persist | Phase::Quint => false,
        }
    }

    /// Phases in which the draft may be replaced.
    pub fn draft_open(self) -> bool {
        match self {
            Phase::Seed | Phase::Adversary | Phase::Audit => true,
            Phase::Persist | Phase::Quint => false,
        }
    }
}

impl fmt::Display for Phase {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

macro_rules! str_enum {
    ($(#[$m:meta])* $name:ident { $($(#[$vm:meta])* $var:ident => $s:literal),+ $(,)? }) => {
        $(#[$m])*
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub enum $name { $($(#[$vm])* $var),+ }

        impl $name {
            /// Every variant, in declaration (and Python enum) order.
            pub const ALL: &'static [$name] = &[$($name::$var),+];

            pub fn as_str(self) -> &'static str {
                match self { $($name::$var => $s),+ }
            }

            pub fn parse(s: &str) -> Option<$name> {
                match s { $($s => Some($name::$var),)+ _ => None }
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(self.as_str())
            }
        }
    };
}

str_enum!(Lens {
    HostileWorld => "hostile_world",
    Liveness => "liveness",
    Attacker => "attacker",
    EdgeCase => "edge_case",
    Conflict => "conflict",
    Audit => "audit",
    Mutant => "mutant",
    /// Code (or a proposed diff) does something no modeled transition covers.
    Drift => "drift",
});

str_enum!(RulingKind { Never => "never", Fine => "fine", Depends => "depends", Other => "other" });

str_enum!(ItemKind {
    Property => "P",
    Constraint => "C",
    Freedom => "F",
    Missing => "M",
    Decision => "D",
});

str_enum!(MessageKind {
    Ruling => "ruling",
    Challenge => "challenge",
    Proposal => "proposal",
    PhaseRequest => "phase_request",
});

str_enum!(MessageStatus { Pending => "pending", Claimed => "claimed", Answered => "answered" });

str_enum!(EvidenceAxis {
    /// The Quint model.
    Spec => "spec",
    /// The implementation and its bridge to the model.
    Impl => "impl",
});

str_enum!(
    /// How well the model is checked, weakest first.
    SpecLabel {
        ChatElicited => "chat-elicited",
        QuintSimulated => "quint-simulated",
        MutantTested => "mutant-tested",
        ModelChecked => "model-checked",
    }
);

str_enum!(
    /// How well the code is checked, weakest first.
    ImplLabel {
        NoEvidence => "none",
        UnitTested => "unit-tested",
        ItfConformance => "itf-conformance",
        DstFuzzed => "DST/fuzzed",
        Proved => "proved",
    }
);

str_enum!(
    /// The schema-1 single ladder. Only v1 log entries use it; kept so they replay unchanged.
    V1Label {
        ChatElicited => "chat-elicited",
        QuintSimulated => "quint-simulated",
        MutantTested => "mutant-tested",
        ModelChecked => "model-checked",
        DstFuzzed => "DST/fuzzed",
        Proved => "proved",
    }
);

impl SpecLabel {
    pub const FLOOR: SpecLabel = SpecLabel::ChatElicited;

    /// Position on the axis, weakest = 0.
    pub fn rank(self) -> u8 {
        match self {
            SpecLabel::ChatElicited => 0,
            SpecLabel::QuintSimulated => 1,
            SpecLabel::MutantTested => 2,
            SpecLabel::ModelChecked => 3,
        }
    }
}

impl ImplLabel {
    pub const FLOOR: ImplLabel = ImplLabel::NoEvidence;

    /// Position on the axis, weakest = 0.
    pub fn rank(self) -> u8 {
        match self {
            ImplLabel::NoEvidence => 0,
            ImplLabel::UnitTested => 1,
            ImplLabel::ItfConformance => 2,
            ImplLabel::DstFuzzed => 3,
            ImplLabel::Proved => 4,
        }
    }
}

impl V1Label {
    pub const FLOOR: V1Label = V1Label::ChatElicited;

    /// Position on the schema-1 ladder, weakest = 0.
    pub fn rank(self) -> u8 {
        match self {
            V1Label::ChatElicited => 0,
            V1Label::QuintSimulated => 1,
            V1Label::MutantTested => 2,
            V1Label::ModelChecked => 3,
            V1Label::DstFuzzed => 4,
            V1Label::Proved => 5,
        }
    }
}

/// An item id such as `C3`: kind letter plus a number in 1..=99999.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ItemId {
    pub kind: ItemKind,
    pub num: u32,
}

impl ItemId {
    pub fn new(kind: ItemKind, num: u32) -> ItemId {
        ItemId { kind, num }
    }
}

impl fmt::Display for ItemId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}{}", self.kind.as_str(), self.num)
    }
}

/// A trace id such as `T7`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TraceId {
    pub num: u32,
}

impl TraceId {
    pub fn new(num: u32) -> TraceId {
        TraceId { num }
    }
}

impl fmt::Display for TraceId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "T{}", self.num)
    }
}

/// A host-contract id such as `H2`, chosen by the agent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HostId {
    pub num: u32,
}

impl HostId {
    pub fn new(num: u32) -> HostId {
        HostId { num }
    }
}

impl fmt::Display for HostId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "H{}", self.num)
    }
}

/// What a message refers to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MessageRef {
    Draft,
    Trace(TraceId),
    Item(ItemId),
    /// Phase requests name their target phase.
    Phase(Phase),
}

impl fmt::Display for MessageRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            MessageRef::Draft => f.write_str("draft"),
            MessageRef::Trace(t) => t.fmt(f),
            MessageRef::Item(i) => i.fmt(f),
            MessageRef::Phase(p) => p.fmt(f),
        }
    }
}

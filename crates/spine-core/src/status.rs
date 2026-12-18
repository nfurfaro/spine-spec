//! Claim leases, the ledger status label, and program status (who has the next move).

use crate::state::{Message, State};
use crate::types::{MessageKind, MessageRef, MessageStatus, Phase, Timestamp};

/// A claim with no agent command for this long can be claimed again.
pub const LEASE_SECS: i64 = 600;

/// The moment a message's lease started: the later of its claim and the agent's last non-claim
/// command. `None` if the message is not claimed.
fn lease_start(last_agent_at: Option<&Timestamp>, m: &Message) -> Option<i64> {
    match m.status {
        MessageStatus::Claimed => {}
        MessageStatus::Pending | MessageStatus::Answered => return None,
    }
    let claimed = m.claim.as_ref()?.at.epoch;
    let agent = match last_agent_at {
        Some(t) => t.epoch,
        None => 0,
    };
    Some(if claimed > agent { claimed } else { agent })
}

pub(crate) fn lease_expired_with(
    last_agent_at: Option<&Timestamp>,
    m: &Message,
    now: &Timestamp,
) -> bool {
    match lease_start(last_agent_at, m) {
        Some(since) => now.epoch.saturating_sub(since) >= LEASE_SECS,
        None => false,
    }
}

/// A claim lapses after `LEASE_SECS` with no agent command since the claim.
pub fn lease_expired(st: &State, m: &Message, now: &Timestamp) -> bool {
    lease_expired_with(st.last_agent_at.as_ref(), m, now)
}

/// Seqs of claimed messages whose lease has lapsed at `now`.
pub fn expired_claims(st: &State, now: &Timestamp) -> Vec<u64> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < st.messages.len() {
        if let Some(m) = st.messages.get(i) {
            if lease_expired(st, m, now) {
                out.push(m.seq);
            }
        }
        i += 1;
    }
    out
}

/// `FROZEN (e<n>)` once the spec is frozen and the phase is persist or quint, else `DRAFT`.
pub fn ledger_status_label(st: &State) -> String {
    let frozen_phase = match st.phase {
        Phase::Persist | Phase::Quint => true,
        Phase::Seed | Phase::Adversary | Phase::Audit => false,
    };
    if frozen_phase && st.freeze_epoch != 0 {
        format!("FROZEN (e{})", st.freeze_epoch)
    } else {
        "DRAFT".to_string()
    }
}

/// OSC 7501 `kind`, set exactly when the program is blocked.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BlockedKind {
    Permission,
    Question,
    Auth,
}

impl BlockedKind {
    pub fn as_str(self) -> &'static str {
        match self {
            BlockedKind::Permission => "permission",
            BlockedKind::Question => "question",
            BlockedKind::Auth => "auth",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProgramState {
    Idle,
    Working,
    Done,
    Blocked(BlockedKind),
    Error,
}

impl ProgramState {
    pub fn as_str(self) -> &'static str {
        match self {
            ProgramState::Idle => "idle",
            ProgramState::Working => "working",
            ProgramState::Done => "done",
            ProgramState::Blocked(_) => "blocked",
            ProgramState::Error => "error",
        }
    }

    pub fn kind(self) -> Option<BlockedKind> {
        match self {
            ProgramState::Blocked(k) => Some(k),
            ProgramState::Idle
            | ProgramState::Working
            | ProgramState::Done
            | ProgramState::Error => None,
        }
    }
}

/// What a terminal tab should show for this session (OSC 7501).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProgramStatus {
    pub state: ProgramState,
    pub title: String,
    pub msg: String,
}

fn capitalize(s: &str) -> String {
    let mut out = String::new();
    let mut first = true;
    for c in s.chars() {
        if first {
            out.extend(c.to_uppercase());
            first = false;
        } else {
            out.extend(c.to_lowercase());
        }
    }
    out
}

/// Who has the next move, as one status record. First match wins: the user's move outranks the agent's.
pub fn program_status(st: &State, now: &Timestamp) -> ProgramStatus {
    let title = if st.title.is_empty() {
        "Untitled spec".to_string()
    } else {
        st.title.clone()
    };
    if !expired_claims(st, now).is_empty() {
        return ProgramStatus {
            state: ProgramState::Blocked(BlockedKind::Question),
            title,
            msg: "The agent claimed a message and went quiet. Run spine inbox --claim in a live agent session."
                .to_string(),
        };
    }
    if let Some(live) = st.current_trace() {
        let n = live.id.num;
        if live.status.ruling().is_none() {
            return ProgramStatus {
                state: ProgramState::Blocked(BlockedKind::Question),
                title,
                msg: format!("Scenario {n} needs your ruling: {}", live.title),
            };
        }
        let mut unclaimed = false;
        let mut i = 0;
        while i < st.messages.len() {
            if let Some(m) = st.messages.get(i) {
                if m.kind == MessageKind::Ruling
                    && m.ref_ == Some(MessageRef::Trace(live.id))
                    && m.status == MessageStatus::Pending
                {
                    unclaimed = true;
                }
            }
            i += 1;
        }
        let msg = if unclaimed {
            format!("Waiting for the agent to pick up your ruling on scenario {n}.")
        } else {
            format!("The agent is recording your ruling on scenario {n}.")
        };
        return ProgramStatus {
            state: ProgramState::Working,
            title,
            msg,
        };
    }
    let mut waiting = false;
    let mut any_claimed = false;
    let mut i = 0;
    while i < st.messages.len() {
        if let Some(m) = st.messages.get(i) {
            match m.status {
                MessageStatus::Answered => {}
                MessageStatus::Pending => waiting = true,
                MessageStatus::Claimed => {
                    waiting = true;
                    any_claimed = true;
                }
            }
        }
        i += 1;
    }
    if waiting {
        let msg = if any_claimed {
            "The agent has your message."
        } else {
            "Waiting for the agent to pick up your message."
        };
        return ProgramStatus {
            state: ProgramState::Working,
            title,
            msg: msg.to_string(),
        };
    }
    if st.phase == Phase::Persist {
        return ProgramStatus {
            state: ProgramState::Done,
            title,
            msg: format!(
                "Spec frozen (e{}). The ledger is ready to render and commit.",
                st.freeze_epoch
            ),
        };
    }
    ProgramStatus {
        state: ProgramState::Idle,
        title,
        msg: format!(
            "{}: the agent has the next move.",
            capitalize(st.phase.as_str())
        ),
    }
}

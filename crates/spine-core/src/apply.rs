//! The transition function. Pure: `apply` clones, mutates the clone, checks invariants, returns.
//!
//! Every rule validates fully before it mutates anything, and every message matches the Python
//! reference byte for byte (agents read them).

use crate::command::{
    Command, EvidenceTarget, PropertySpec, PushTrace, RecordItem, RecordKind, ReplyMessage,
    ResolveMissing, ResolveTrace, RetireItem, RuleTrace, SendKind, SendMessage, SetDraft,
    SetEvidence, SetPhase, SubjectRef,
};
use crate::error::SpineError;
use crate::evidence::proved_detail_problem;
use crate::invariants::check_invariants;
use crate::state::{
    Assigned, Claim, Item, ItemStatus, Message, Outcome, Ruling, State, Trace, TraceState,
};
use crate::status::lease_expired_with;
use crate::types::{
    ImplLabel, ItemId, ItemKind, Lens, MessageKind, MessageRef, MessageStatus, Phase, RulingKind,
    SpecLabel, Timestamp, TraceId, V1Label,
};

fn reject(msg: String) -> SpineError {
    SpineError::Rejected(msg)
}

fn item_index(st: &State, id: &ItemId) -> Option<usize> {
    let mut i = 0;
    while i < st.items.len() {
        if let Some(item) = st.items.get(i) {
            if item.id == *id {
                return Some(i);
            }
        }
        i += 1;
    }
    None
}

fn trace_index(st: &State, id: &TraceId) -> Option<usize> {
    let mut i = 0;
    while i < st.traces.len() {
        if let Some(t) = st.traces.get(i) {
            if t.id == *id {
                return Some(i);
            }
        }
        i += 1;
    }
    None
}

fn message_index(st: &State, seq: u64) -> Option<usize> {
    let mut i = 0;
    while i < st.messages.len() {
        if let Some(m) = st.messages.get(i) {
            if m.seq == seq {
                return Some(i);
            }
        }
        i += 1;
    }
    None
}

fn missing(what: &str) -> SpineError {
    SpineError::Invariant(format!("{what} vanished during a transition"))
}

/// A counter increment that overflowed (unreachable within the parse limits) is a typed error.
fn bump<T>(o: Option<T>, what: &str) -> Result<T, SpineError> {
    match o {
        Some(v) => Ok(v),
        None => Err(SpineError::Invariant(format!("{what} overflow"))),
    }
}

/// Unwrap a lookup the rule has already established, as a typed error instead of a panic.
fn some<T>(o: Option<T>, what: &str) -> Result<T, SpineError> {
    match o {
        Some(v) => Ok(v),
        None => Err(missing(what)),
    }
}

/// The index of an existing, active item, or the rejection `what: ...`.
fn active(st: &State, id: &ItemId, what: &str) -> Result<usize, SpineError> {
    let idx = match item_index(st, id) {
        Some(i) => i,
        None => return Err(reject(format!("{what}: no such item {id}"))),
    };
    let item = some(st.items.get(idx), "item")?;
    if !item.status.is_active() {
        return Err(reject(format!(
            "{what}: {id} is {}, not active",
            item.status
        )));
    }
    Ok(idx)
}

fn next_item_id(st: &mut State, kind: ItemKind) -> Result<ItemId, SpineError> {
    let slot = st.counters.slot(kind);
    let n = bump(slot.checked_add(1), "item counter")?;
    *slot = n;
    Ok(ItemId::new(kind, n))
}

fn next_trace_id(st: &mut State) -> Result<TraceId, SpineError> {
    let n = bump(st.counters.t.checked_add(1), "trace counter")?;
    st.counters.t = n;
    Ok(TraceId::new(n))
}

fn new_message(
    st: &mut State,
    kind: MessageKind,
    ref_: Option<MessageRef>,
    text: &str,
    client_msg_id: &str,
    now: &Timestamp,
) -> Result<u64, SpineError> {
    let seq = bump(st.counters.msg.checked_add(1), "message counter")?;
    st.counters.msg = seq;
    st.messages.push(Message {
        seq,
        kind,
        ref_,
        text: text.to_string(),
        client_msg_id: client_msg_id.to_string(),
        created_at: now.clone(),
        status: MessageStatus::Pending,
        reply: String::new(),
        claim: None,
    });
    Ok(seq)
}

fn new_item(id: ItemId, text: &str, now: &Timestamp) -> Item {
    Item {
        id,
        text: text.to_string(),
        created_at: now.clone(),
        witness: String::new(),
        origin_trace: None,
        target_tier: String::new(),
        spec_evidence: SpecLabel::FLOOR,
        spec_detail: String::new(),
        impl_evidence: ImplLabel::FLOOR,
        impl_detail: String::new(),
        v1_evidence: V1Label::FLOOR,
        status: ItemStatus::Active,
        resolution: String::new(),
        fields: None,
    }
}

/// An earlier message with this client id, if any (idempotent retries).
fn seen_client_id(st: &State, cid: &str) -> Option<u64> {
    let mut i = 0;
    while i < st.messages.len() {
        if let Some(m) = st.messages.get(i) {
            if m.client_msg_id == cid {
                return Some(m.seq);
            }
        }
        i += 1;
    }
    None
}

fn duplicate(seq: u64) -> Outcome {
    Outcome {
        assigned: vec![Assigned::Message(seq)],
        wake_seqs: Vec::new(),
        claimed: Vec::new(),
        duplicate: true,
    }
}

fn assigned_only(a: Assigned) -> Outcome {
    Outcome {
        assigned: vec![a],
        wake_seqs: Vec::new(),
        claimed: Vec::new(),
        duplicate: false,
    }
}

/// Rewording a property resets both axes: the old evidence was for different words.
fn reset_evidence(item: &mut Item) {
    item.spec_evidence = SpecLabel::FLOOR;
    item.spec_detail = String::new();
    item.impl_evidence = ImplLabel::FLOOR;
    item.impl_detail = String::new();
    item.v1_evidence = V1Label::FLOOR;
}

fn apply_set_draft(st: &mut State, c: &SetDraft, now: &Timestamp) -> Result<Outcome, SpineError> {
    if !st.phase.draft_open() {
        return Err(reject(format!(
            "the draft is frozen in phase {}; reopen adversary first",
            st.phase
        )));
    }
    let mut i = 0;
    while i < c.properties.len() {
        if let Some(PropertySpec { id: Some(a), .. }) = c.properties.get(i) {
            let mut j = i + 1;
            while j < c.properties.len() {
                if let Some(PropertySpec { id: Some(b), .. }) = c.properties.get(j) {
                    if a == b {
                        return Err(reject("a property id appears twice".to_string()));
                    }
                }
                j += 1;
            }
        }
        i += 1;
    }
    let mut i = 0;
    while i < c.properties.len() {
        if let Some(PropertySpec { id: Some(pid), .. }) = c.properties.get(i) {
            active(st, pid, "set_draft")?;
        }
        i += 1;
    }
    let mut assigned: Vec<Assigned> = Vec::new();
    let mut order: Vec<ItemId> = Vec::new();
    let mut i = 0;
    while i < c.properties.len() {
        let p = some(c.properties.get(i), "property")?;
        match p.id {
            None => {
                let pid = next_item_id(st, ItemKind::Property)?;
                let mut item = new_item(pid, &p.text, now);
                item.target_tier = p.target_tier.clone();
                st.items.push(item);
                assigned.push(Assigned::Item(pid));
                order.push(pid);
            }
            Some(pid) => {
                let idx = some(item_index(st, &pid), "property")?;
                let item = some(st.items.get_mut(idx), "property")?;
                if item.text != p.text {
                    reset_evidence(item);
                }
                item.text = p.text.clone();
                item.target_tier = p.target_tier.clone();
                order.push(pid);
            }
        }
        i += 1;
    }
    let mut i = 0;
    while i < st.property_order.len() {
        if let Some(&pid) = st.property_order.get(i) {
            let mut kept = false;
            let mut j = 0;
            while j < order.len() {
                if order.get(j) == Some(&pid) {
                    kept = true;
                }
                j += 1;
            }
            if !kept {
                let idx = some(item_index(st, &pid), "property")?;
                let item = some(st.items.get_mut(idx), "property")?;
                item.status = ItemStatus::Retired {
                    reason: "dropped from the draft".to_string(),
                };
            }
        }
        i += 1;
    }
    st.property_order = order;
    st.title = c.title.clone();
    st.boundary = c.boundary.clone();
    st.taste = c.taste.clone();
    st.fault_model = c.fault_model.clone();
    st.host_contracts = c.host_contracts.clone();
    Ok(Outcome {
        assigned,
        wake_seqs: Vec::new(),
        claimed: Vec::new(),
        duplicate: false,
    })
}

fn apply_push_trace(st: &mut State, c: &PushTrace, now: &Timestamp) -> Result<Outcome, SpineError> {
    if !st.phase.shows_traces() {
        return Err(reject(format!(
            "traces are only shown in adversary or audit, not {}",
            st.phase
        )));
    }
    if let Some(live) = st.current_trace() {
        return Err(reject(format!(
            "{} is still {}; resolve it first (one trace at a time)",
            live.id,
            live.status.as_str()
        )));
    }
    let mut i = 0;
    while i < c.conflict_with.len() {
        if let Some(iid) = c.conflict_with.get(i) {
            active(st, iid, "conflict_with")?;
        }
        i += 1;
    }
    match c.lens {
        Lens::Conflict => {
            if c.conflict_with.is_empty() {
                return Err(reject(
                    "a conflict trace must name the item(s) it conflicts with".to_string(),
                ));
            }
        }
        Lens::Drift => {
            if st.freeze_epoch < 1 {
                return Err(reject(
                    "drift is measured against a frozen spec; freeze it (audit -> persist) first"
                        .to_string(),
                ));
            }
        }
        Lens::HostileWorld
        | Lens::Liveness
        | Lens::Attacker
        | Lens::EdgeCase
        | Lens::Audit
        | Lens::Mutant => {}
    }
    let tid = next_trace_id(st)?;
    st.traces.push(Trace {
        id: tid,
        lens: c.lens,
        title: c.title.clone(),
        steps: c.steps.clone(),
        expected: c.expected.clone(),
        actual: c.actual.clone(),
        options: c.options.clone(),
        conflict_with: c.conflict_with.clone(),
        created_at: now.clone(),
        status: TraceState::Open,
    });
    Ok(assigned_only(Assigned::Trace(tid)))
}

fn apply_rule_trace(st: &mut State, c: &RuleTrace, now: &Timestamp) -> Result<Outcome, SpineError> {
    if let Some(seq) = seen_client_id(st, &c.client_msg_id) {
        return Ok(duplicate(seq));
    }
    let tidx = match trace_index(st, &c.trace_id) {
        Some(i) => i,
        None => return Err(reject(format!("no such trace {}", c.trace_id))),
    };
    let trace = some(st.traces.get(tidx), "trace")?;
    match trace.status {
        TraceState::Open => {}
        TraceState::Ruled(_) | TraceState::Resolved { .. } => {
            return Err(reject(format!(
                "{} was already ruled; challenge it instead",
                c.trace_id
            )));
        }
    }
    let kind = match c.option_index {
        None => RulingKind::Other,
        Some(ix) => match trace.options.get(usize::from(ix)) {
            Some(o) => o.ruling,
            None => {
                return Err(reject(
                    "option_index out of range for this trace".to_string(),
                ));
            }
        },
    };
    let seq = new_message(
        st,
        MessageKind::Ruling,
        Some(MessageRef::Trace(c.trace_id)),
        &c.text,
        &c.client_msg_id,
        now,
    )?;
    let trace = some(st.traces.get_mut(tidx), "trace")?;
    trace.status = TraceState::Ruled(Ruling {
        option_index: c.option_index,
        kind,
        text: c.text.clone(),
        at: now.clone(),
        message_seq: seq,
    });
    Ok(Outcome {
        assigned: vec![Assigned::Message(seq)],
        wake_seqs: vec![seq],
        claimed: Vec::new(),
        duplicate: false,
    })
}

fn apply_record_item(
    st: &mut State,
    c: &RecordItem,
    now: &Timestamp,
) -> Result<Outcome, SpineError> {
    if !st.phase.shows_traces() {
        return Err(reject(format!(
            "ledger items are recorded in adversary or audit, not {}",
            st.phase
        )));
    }
    if let Some(tid) = c.trace_id {
        match st.trace(&tid) {
            None => return Err(reject(format!("no such trace {tid}"))),
            Some(t) => match t.status {
                TraceState::Open => return Err(reject(format!("{tid} has not been ruled on yet"))),
                TraceState::Ruled(_) | TraceState::Resolved { .. } => {}
            },
        }
    }
    let mut olds: Vec<usize> = Vec::new();
    let mut i = 0;
    while i < c.supersedes.len() {
        if let Some(sid) = c.supersedes.get(i) {
            olds.push(active(st, sid, "supersedes")?);
        }
        i += 1;
    }
    let mut i = 0;
    while i < olds.len() {
        if let Some(&idx) = olds.get(i) {
            let old = some(st.items.get(idx), "item")?;
            if old.kind() == ItemKind::Property {
                return Err(reject("properties are replaced via set_draft".to_string()));
            }
        }
        i += 1;
    }
    let (kind, fields) = match &c.kind {
        RecordKind::Constraint => (ItemKind::Constraint, None),
        RecordKind::Freedom => (ItemKind::Freedom, None),
        RecordKind::Missing => (ItemKind::Missing, None),
        RecordKind::Decision(f) => (ItemKind::Decision, Some(f.clone())),
    };
    let iid = next_item_id(st, kind)?;
    let mut item = new_item(iid, &c.text, now);
    item.witness = c.witness.clone();
    item.origin_trace = c.trace_id;
    item.fields = fields;
    st.items.push(item);
    let mut i = 0;
    while i < olds.len() {
        if let Some(&idx) = olds.get(i) {
            let old = some(st.items.get_mut(idx), "item")?;
            old.status = ItemStatus::Superseded { by: iid };
        }
        i += 1;
    }
    Ok(assigned_only(Assigned::Item(iid)))
}

fn apply_resolve_trace(st: &mut State, c: &ResolveTrace) -> Result<Outcome, SpineError> {
    let tidx = match trace_index(st, &c.trace_id) {
        Some(i) => i,
        None => return Err(reject(format!("no such trace {}", c.trace_id))),
    };
    let trace = some(st.traces.get(tidx), "trace")?;
    let ruling = match &trace.status {
        TraceState::Ruled(r) => r.clone(),
        TraceState::Open | TraceState::Resolved { .. } => {
            return Err(reject(format!(
                "{} is {}; only a ruled trace can be resolved",
                c.trace_id,
                trace.status.as_str()
            )));
        }
    };
    let mut i = 0;
    while i < c.items.len() {
        if let Some(iid) = c.items.get(i) {
            if item_index(st, iid).is_none() {
                return Err(reject(format!("resolve_trace: no such item {iid}")));
            }
        }
        i += 1;
    }
    if c.items.is_empty() && c.note.is_empty() {
        return Err(reject(
            "resolve_trace needs the items it produced or a note explaining why none".to_string(),
        ));
    }
    let seq = ruling.message_seq;
    let trace = some(st.traces.get_mut(tidx), "trace")?;
    trace.status = TraceState::Resolved {
        ruling,
        items: c.items.clone(),
        note: c.note.clone(),
    };
    let mut i = 0;
    while i < st.messages.len() {
        if let Some(m) = st.messages.get_mut(i) {
            if m.seq == seq {
                m.status = MessageStatus::Answered;
            }
        }
        i += 1;
    }
    Ok(Outcome::default())
}

fn apply_resolve_missing(st: &mut State, c: &ResolveMissing) -> Result<Outcome, SpineError> {
    let idx = active(st, &c.item_id, "resolve_missing")?;
    let item = some(st.items.get_mut(idx), "item")?;
    if item.kind() != ItemKind::Missing {
        return Err(reject(format!("{} is not a missing concept", c.item_id)));
    }
    if !item.resolution.is_empty() {
        return Err(reject(format!("{} is already resolved", c.item_id)));
    }
    item.resolution = c.resolution.clone();
    Ok(Outcome::default())
}

fn apply_retire_item(st: &mut State, c: &RetireItem) -> Result<Outcome, SpineError> {
    let idx = active(st, &c.item_id, "retire_item")?;
    let phase = st.phase;
    let item = some(st.items.get_mut(idx), "item")?;
    if item.kind() == ItemKind::Property {
        return Err(reject("drop properties via set_draft".to_string()));
    }
    if !phase.shows_traces() {
        return Err(reject(format!(
            "items are retired in adversary or audit, not {phase}"
        )));
    }
    item.status = ItemStatus::Retired {
        reason: c.reason.clone(),
    };
    Ok(Outcome::default())
}

fn apply_set_evidence(st: &mut State, c: &SetEvidence) -> Result<Outcome, SpineError> {
    let idx = active(st, &c.item_id, "set_evidence")?;
    let item = some(st.items.get_mut(idx), "item")?;
    if !item.is_graded() {
        return Err(reject(
            "evidence applies to properties and constraints".to_string(),
        ));
    }
    let floor = match c.target {
        EvidenceTarget::V1(l) => l == V1Label::FLOOR,
        EvidenceTarget::Spec(l) => l == SpecLabel::FLOOR,
        EvidenceTarget::Impl(l) => l == ImplLabel::FLOOR,
    };
    if !floor && c.detail.is_empty() {
        return Err(reject(
            "evidence above the floor needs detail: the exact command, seed, and bounds observed"
                .to_string(),
        ));
    }
    let has_model = item.spec_evidence != SpecLabel::FLOOR;
    match c.target {
        EvidenceTarget::V1(label) => {
            // Schema-1 entry: one ladder, routed to the axis each label belongs to. No schema-2
            // gates, so logs written before the split replay unchanged.
            item.v1_evidence = label;
            match label {
                V1Label::ChatElicited => {
                    item.spec_evidence = SpecLabel::FLOOR;
                    item.spec_detail = String::new();
                    item.impl_evidence = ImplLabel::FLOOR;
                    item.impl_detail = String::new();
                }
                V1Label::QuintSimulated => {
                    item.spec_evidence = SpecLabel::QuintSimulated;
                    item.spec_detail = c.detail.clone();
                }
                V1Label::MutantTested => {
                    item.spec_evidence = SpecLabel::MutantTested;
                    item.spec_detail = c.detail.clone();
                }
                V1Label::ModelChecked => {
                    item.spec_evidence = SpecLabel::ModelChecked;
                    item.spec_detail = c.detail.clone();
                }
                V1Label::DstFuzzed => {
                    item.impl_evidence = ImplLabel::DstFuzzed;
                    item.impl_detail = c.detail.clone();
                }
                V1Label::Proved => {
                    item.impl_evidence = ImplLabel::Proved;
                    item.impl_detail = c.detail.clone();
                }
            }
        }
        EvidenceTarget::Spec(label) => {
            if label == SpecLabel::FLOOR && item.impl_evidence == ImplLabel::ItfConformance {
                return Err(reject(format!(
                    "{} claims itf-conformance against its model; lower the impl axis before dropping the spec axis to {}",
                    item.id,
                    SpecLabel::FLOOR
                )));
            }
            item.spec_evidence = label;
            item.spec_detail = c.detail.clone();
        }
        EvidenceTarget::Impl(label) => {
            let (needs_model, bridge, proved) = match label {
                ImplLabel::ItfConformance => (true, false, false),
                ImplLabel::DstFuzzed => (false, true, false),
                ImplLabel::Proved => (false, true, true),
                ImplLabel::NoEvidence | ImplLabel::UnitTested => (false, false, false),
            };
            if needs_model && !has_model {
                return Err(reject(format!(
                    "{} has no Quint model to conform to (spec is {})",
                    item.id,
                    SpecLabel::FLOOR
                )));
            }
            if bridge && has_model && item.impl_evidence.rank() < ImplLabel::ItfConformance.rank() {
                return Err(reject(format!(
                    "bridge gate: {} has a Quint model, so the code must reach itf-conformance against it \
                     before claiming {} (it is at {})",
                    item.id, label, item.impl_evidence
                )));
            }
            if proved {
                if item.spec_evidence.rank() < SpecLabel::MutantTested.rank() {
                    return Err(reject(format!(
                        "Phase 6 starts after Phase 5: {} needs spec >= mutant-tested before impl 'proved'",
                        item.id
                    )));
                }
                if let Some(p) = proved_detail_problem(&c.detail) {
                    return Err(SpineError::Rejected(p.message()));
                }
            }
            item.impl_evidence = label;
            item.impl_detail = c.detail.clone();
        }
    }
    Ok(Outcome::default())
}

fn apply_set_phase(st: &mut State, c: &SetPhase) -> Result<Outcome, SpineError> {
    if !st.phase.can_move_to(c.to) {
        return Err(reject(format!("cannot move from {} to {}", st.phase, c.to)));
    }
    if st.phase == Phase::Seed {
        let b = &st.boundary;
        let drafted = !b.state.is_empty()
            && !b.events.is_empty()
            && !b.effects.is_empty()
            && !b.outside.is_empty()
            && !st.property_order.is_empty();
        if !drafted {
            return Err(reject(
                "set the draft (boundary + properties) before leaving seed".to_string(),
            ));
        }
    }
    let leaves_traces = match c.to {
        Phase::Audit | Phase::Persist => true,
        Phase::Seed | Phase::Adversary | Phase::Quint => false,
    };
    if leaves_traces {
        if let Some(live) = st.current_trace() {
            return Err(reject(format!(
                "resolve {} before moving to {}",
                live.id, c.to
            )));
        }
    }
    if c.to == Phase::Persist && st.phase == Phase::Audit {
        st.freeze_epoch = bump(st.freeze_epoch.checked_add(1), "freeze epoch")?;
    }
    st.phase = c.to;
    // A phase move answers any pending request for it.
    let mut i = 0;
    while i < st.messages.len() {
        if let Some(m) = st.messages.get_mut(i) {
            if m.kind == MessageKind::PhaseRequest
                && m.ref_ == Some(MessageRef::Phase(c.to))
                && m.status != MessageStatus::Answered
            {
                m.status = MessageStatus::Answered;
                if m.reply.is_empty() {
                    m.reply = format!("Moved to {}.", c.to);
                }
            }
        }
        i += 1;
    }
    Ok(Outcome::default())
}

fn apply_send_message(
    st: &mut State,
    c: &SendMessage,
    now: &Timestamp,
) -> Result<Outcome, SpineError> {
    if let Some(seq) = seen_client_id(st, &c.client_msg_id) {
        return Ok(duplicate(seq));
    }
    let (kind, subject) = match c.kind {
        SendKind::Challenge(s) => (MessageKind::Challenge, s),
        SendKind::Proposal(s) => (MessageKind::Proposal, s),
        SendKind::PhaseRequest(_) => (MessageKind::PhaseRequest, None),
    };
    let ref_ = match subject {
        None => None,
        Some(SubjectRef::Draft) => Some(MessageRef::Draft),
        Some(SubjectRef::Trace(tid)) => {
            if trace_index(st, &tid).is_none() {
                return Err(reject(format!("no such trace {tid}")));
            }
            Some(MessageRef::Trace(tid))
        }
        Some(SubjectRef::Item(iid)) => {
            if item_index(st, &iid).is_none() {
                return Err(reject(format!("no such item {iid}")));
            }
            Some(MessageRef::Item(iid))
        }
    };
    let ref_ = match c.kind {
        SendKind::PhaseRequest(to) => {
            if !st.phase.can_move_to(to) {
                return Err(reject(format!("cannot request {} from {}", to, st.phase)));
            }
            Some(MessageRef::Phase(to))
        }
        SendKind::Challenge(_) | SendKind::Proposal(_) => ref_,
    };
    let seq = new_message(st, kind, ref_, &c.text, &c.client_msg_id, now)?;
    Ok(Outcome {
        assigned: vec![Assigned::Message(seq)],
        wake_seqs: vec![seq],
        claimed: Vec::new(),
        duplicate: false,
    })
}

fn apply_claim(st: &mut State, now: &Timestamp) -> Result<Outcome, SpineError> {
    let last_agent_at = st.last_agent_at.clone();
    let mut claimed = Vec::new();
    let mut i = 0;
    while i < st.messages.len() {
        if let Some(m) = st.messages.get_mut(i) {
            let claimable = m.status == MessageStatus::Pending
                || lease_expired_with(last_agent_at.as_ref(), m, now);
            if claimable {
                let prior = match &m.claim {
                    Some(c) => c.count,
                    None => 0,
                };
                let count = bump(prior.checked_add(1), "claim count")?;
                m.status = MessageStatus::Claimed;
                m.claim = Some(Claim {
                    at: now.clone(),
                    count,
                });
                claimed.push(m.seq);
            }
        }
        i += 1;
    }
    Ok(Outcome {
        assigned: Vec::new(),
        wake_seqs: Vec::new(),
        claimed,
        duplicate: false,
    })
}

fn apply_reply(st: &mut State, c: &ReplyMessage) -> Result<Outcome, SpineError> {
    let idx = match message_index(st, c.seq) {
        Some(i) => i,
        None => return Err(reject(format!("no such message #{}", c.seq))),
    };
    let msg = some(st.messages.get_mut(idx), "message")?;
    if msg.kind == MessageKind::Ruling {
        return Err(reject(
            "rulings are answered by resolve_trace, not reply_message".to_string(),
        ));
    }
    if msg.status == MessageStatus::Answered {
        return Err(reject(format!("message #{} is already answered", c.seq)));
    }
    msg.status = MessageStatus::Answered;
    msg.reply = c.text.clone();
    Ok(Outcome::default())
}

/// The transition rules, applied in place, without the invariant check or the log-length bump.
///
/// Every rule validates before it mutates, so on `Err` the state is unchanged in practice, but
/// callers that need that guarantee must use [`apply`]. Replay uses this directly so it can report
/// a persisted duplicate or a wrong `assigned` list before checking invariants, as the reference does.
pub fn step(st: &mut State, cmd: &Command, now: &Timestamp) -> Result<Outcome, SpineError> {
    let out = match cmd {
        Command::SetDraft(c) => apply_set_draft(st, c, now)?,
        Command::PushTrace(c) => apply_push_trace(st, c, now)?,
        Command::RuleTrace(c) => apply_rule_trace(st, c, now)?,
        Command::RecordItem(c) => apply_record_item(st, c, now)?,
        Command::ResolveTrace(c) => apply_resolve_trace(st, c)?,
        Command::ResolveMissing(c) => apply_resolve_missing(st, c)?,
        Command::RetireItem(c) => apply_retire_item(st, c)?,
        Command::SetEvidence(c) => apply_set_evidence(st, c)?,
        Command::SetPhase(c) => apply_set_phase(st, c)?,
        Command::SendMessage(c) => apply_send_message(st, c, now)?,
        Command::ClaimMessages => apply_claim(st, now)?,
        Command::ReplyMessage(c) => apply_reply(st, c)?,
    };
    if cmd.renews_leases() {
        st.last_agent_at = Some(now.clone());
    }
    Ok(out)
}

/// The pure transition: never mutates `state`. A duplicate (an idempotent retry of a
/// `client_msg_id`) returns the state unchanged with `Outcome::duplicate` set and must not be
/// persisted. An accepted command bumps `log_len` and must satisfy every invariant.
pub fn apply(
    state: &State,
    cmd: &Command,
    now: &Timestamp,
) -> Result<(State, Outcome), SpineError> {
    let mut next = state.clone();
    let out = step(&mut next, cmd, now)?;
    if out.duplicate {
        return Ok((state.clone(), out));
    }
    next.log_len = bump(next.log_len.checked_add(1), "log length")?;
    check_invariants(&next)?;
    Ok((next, out))
}

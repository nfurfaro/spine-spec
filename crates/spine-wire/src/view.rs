//! JSON snapshots the browser and the CLI read: `view` and the claim payload. Key order matches
//! the reference (the CLI prints these in insertion order).

use serde_json::{Map, Value, json};
use spine_core::{
    Item, ItemStatus, LEASE_SECS, Message, MessageRef, Phase, State, Timestamp, Trace, TraceState,
    evidence_ceiling, expired_claims, ledger_status_label,
};

fn opt_str<T: ToString>(v: Option<T>) -> Value {
    match v {
        Some(x) => Value::from(x.to_string()),
        None => Value::Null,
    }
}

fn strs<T: ToString>(items: &[T]) -> Value {
    Value::Array(items.iter().map(|x| Value::from(x.to_string())).collect())
}

pub fn item_json(i: &Item) -> Value {
    let (superseded_by, retired_reason) = match &i.status {
        ItemStatus::Active => (None, String::new()),
        ItemStatus::Superseded { by } => (Some(*by), String::new()),
        ItemStatus::Retired { reason } => (None, reason.clone()),
    };
    let fields = match &i.fields {
        None => Value::Object(Map::new()),
        Some(f) => json!({
            "subject": f.subject, "chosen": f.chosen, "over": f.over, "reason": f.reason,
            "flip_condition": f.flip_condition, "scope": f.scope,
        }),
    };
    json!({
        "id": i.id.to_string(),
        "kind": i.kind().as_str(),
        "text": i.text,
        "created_at": i.created_at.iso,
        "witness": i.witness,
        "origin_trace": opt_str(i.origin_trace),
        "target_tier": i.target_tier,
        "spec_evidence": i.spec_evidence.as_str(),
        "spec_detail": i.spec_detail,
        "impl_evidence": i.impl_evidence.as_str(),
        "impl_detail": i.impl_detail,
        "status": i.status.as_str(),
        "superseded_by": opt_str(superseded_by),
        "retired_reason": retired_reason,
        "resolution": i.resolution,
        "fields": fields,
    })
}

pub fn trace_json(t: &Trace) -> Value {
    let ruling = match t.status.ruling() {
        None => Value::Null,
        Some(r) => json!({
            "option_index": r.option_index,
            "kind": r.kind.as_str(),
            "text": r.text,
            "at": r.at.iso,
            "message_seq": r.message_seq,
        }),
    };
    let (outcome_items, outcome_note) = match &t.status {
        TraceState::Resolved { items, note, .. } => (strs(items), note.clone()),
        TraceState::Open | TraceState::Ruled(_) => (Value::Array(Vec::new()), String::new()),
    };
    let options: Vec<Value> = t
        .options
        .iter()
        .map(|o| json!({"text": o.text, "ruling": o.ruling.as_str(), "recommended": o.recommended}))
        .collect();
    json!({
        "id": t.id.to_string(),
        "lens": t.lens.as_str(),
        "title": t.title,
        "steps": t.steps,
        "expected": t.expected,
        "actual": t.actual,
        "options": options,
        "conflict_with": strs(&t.conflict_with),
        "created_at": t.created_at.iso,
        "status": t.status.as_str(),
        "ruling": ruling,
        "outcome_items": outcome_items,
        "outcome_note": outcome_note,
    })
}

pub fn message_json(m: &Message) -> Value {
    let (claimed_at, claim_count) = match &m.claim {
        Some(c) => (c.at.iso.clone(), c.count),
        None => (String::new(), 0),
    };
    json!({
        "seq": m.seq,
        "kind": m.kind.as_str(),
        "ref": opt_str(m.ref_),
        "text": m.text,
        "created_at": m.created_at.iso,
        "status": m.status.as_str(),
        "reply": m.reply,
        "claimed_at": claimed_at,
        "claim_count": claim_count,
    })
}

/// Phases reachable from `p`, sorted by name.
pub fn allowed_phases(p: Phase) -> Vec<&'static str> {
    let mut out: Vec<&'static str> = Phase::ALL
        .iter()
        .filter(|to| p.can_move_to(**to))
        .map(|to| to.as_str())
        .collect();
    out.sort_unstable();
    out
}

/// Snapshot for the browser and `status`. With `now`, also lists lapsed claims.
pub fn view(st: &State, now: Option<&Timestamp>) -> Value {
    let expired = match now {
        Some(t) => expired_claims(st, t),
        None => Vec::new(),
    };
    let (spec, imp) = evidence_ceiling(st);
    let hosts: Vec<Value> = st
        .host_contracts
        .iter()
        .map(|h| json!({"id": h.id.to_string(), "promise": h.promise, "provider": h.provider, "check": h.check}))
        .collect();
    json!({
        "expired_claims": expired,
        "lease_secs": LEASE_SECS,
        "phase": st.phase.as_str(),
        "allowed_phases": allowed_phases(st.phase),
        "title": st.title,
        "boundary": {
            "state": st.boundary.state, "events": st.boundary.events,
            "effects": st.boundary.effects, "outside": st.boundary.outside,
        },
        "property_order": strs(&st.property_order),
        "taste": st.taste,
        "fault_model": st.fault_model,
        "host_contracts": hosts,
        "items": st.items.iter().map(item_json).collect::<Vec<_>>(),
        "traces": st.traces.iter().map(trace_json).collect::<Vec<_>>(),
        "current_trace": opt_str(st.current_trace().map(|t| t.id)),
        "messages": st.messages.iter().map(message_json).collect::<Vec<_>>(),
        "freeze_epoch": st.freeze_epoch,
        "status_label": ledger_status_label(st),
        "evidence_ceiling": {"spec": spec.as_str(), "impl": imp.as_str()},
        "log_len": st.log_len,
    })
}

/// What the agent sees when it claims messages: each message plus its context.
pub fn claimed_payload(st: &State, seqs: &[u64]) -> Value {
    let mut msgs = Vec::new();
    for m in &st.messages {
        if !seqs.contains(&m.seq) {
            continue;
        }
        let mut d = message_json(m).as_object().cloned().unwrap_or_default();
        if m.claim.as_ref().is_some_and(|c| c.count > 1) {
            d.insert(
                "reclaimed".into(),
                Value::from(
                    "An earlier claim of this message lapsed without an answer (that agent likely died). \
                     Check the ledger for items it already recorded before redoing the work.",
                ),
            );
        }
        let ruling_trace = match (m.kind, m.ref_) {
            (spine_core::MessageKind::Ruling, Some(MessageRef::Trace(tid))) => st.trace(&tid),
            _ => None,
        };
        if let Some(t) = ruling_trace {
            d.insert("trace".into(), trace_json(t));
            if let Some(r) = t.status.ruling() {
                let chosen = r
                    .option_index
                    .and_then(|i| t.options.get(usize::from(i)))
                    .map(|o| o.text.clone());
                d.insert("chosen_option".into(), opt_str(chosen));
                d.insert("ruling_kind".into(), Value::from(r.kind.as_str()));
            }
        } else if let Some(MessageRef::Item(iid)) = m.ref_ {
            if let Some(item) = st.item(&iid) {
                d.insert("item".into(), item_json(item));
            }
        }
        msgs.push(Value::Object(d));
    }
    let active: Vec<Value> = st
        .items
        .iter()
        .filter(|i| i.status.is_active() && i.kind() != spine_core::ItemKind::Property)
        .map(|i| json!({"id": i.id.to_string(), "text": i.text}))
        .collect();
    json!({
        "phase": st.phase.as_str(),
        "messages": msgs,
        "active_ledger": active,
        "reminder": "Check each ruling against active_ledger for conflicts before recording. \
                     A conflicting item must name what it supersedes, or be raised as a 'conflict' trace.",
    })
}

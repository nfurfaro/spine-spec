//! Structural invariants that must hold after every accepted command.
//!
//! One function, one named check per condition, so each can later become a Verus `spec fn` of the
//! same name. Conditions the types already guarantee are listed too, marked "by type", so the set
//! stays comparable with the Python reference's `check_invariants`.

use crate::error::SpineError;
use crate::state::{ItemStatus, State};
use crate::types::{ImplLabel, ItemKind, MessageStatus, SpecLabel};

fn violated(msg: String) -> Result<(), SpineError> {
    Err(SpineError::Invariant(msg))
}

pub fn check_invariants(st: &State) -> Result<(), SpineError> {
    // at_most_one_live_trace: at most one trace is open or ruled.
    let mut live = 0usize;
    let mut i = 0;
    while i < st.traces.len() {
        if let Some(t) = st.traces.get(i) {
            if t.status.is_live() {
                live += 1;
            }
        }
        i += 1;
    }
    if live > 1 {
        return violated("at most one trace may be open or ruled".to_string());
    }

    // ruling_iff_not_open: by type (`TraceState` carries the ruling exactly when not open).

    let mut i = 0;
    while i < st.items.len() {
        if let Some(item) = st.items.get(i) {
            let iid = item.id;
            // item_ids_unique: the reference keys items by id.
            let mut j = i + 1;
            while j < st.items.len() {
                if let Some(other) = st.items.get(j) {
                    if other.id == iid {
                        return violated(format!("{iid}: id mismatch"));
                    }
                }
                j += 1;
            }
            // superseded_by_exists, superseded_not_by_self.
            match &item.status {
                ItemStatus::Superseded { by } => {
                    if st.item(by).is_none() {
                        return violated(format!("{iid} superseded by a missing item"));
                    }
                    if *by == iid {
                        return violated(format!("{iid} superseded by itself"));
                    }
                }
                ItemStatus::Active | ItemStatus::Retired { .. } => {}
            }
            // evidence_labels_known: by type (`SpecLabel`, `ImplLabel`, `V1Label`).
            // itf_needs_model: itf-conformance is against a Quint model.
            if item.impl_evidence == ImplLabel::ItfConformance
                && item.spec_evidence == SpecLabel::FLOOR
            {
                return violated(format!("{iid}: itf-conformance without a Quint model"));
            }
            // only_graded_carry_evidence.
            if !item.is_graded()
                && (item.spec_evidence != SpecLabel::FLOOR
                    || item.impl_evidence != ImplLabel::FLOOR)
            {
                return violated(format!(
                    "{iid}: only properties and constraints carry evidence"
                ));
            }
        }
        i += 1;
    }

    // property_order_active_properties.
    let mut i = 0;
    while i < st.property_order.len() {
        if let Some(pid) = st.property_order.get(i) {
            let ok = match st.item(pid) {
                Some(item) => item.kind() == ItemKind::Property && item.status.is_active(),
                None => false,
            };
            if !ok {
                return violated(format!(
                    "{pid} in property order but not an active property"
                ));
            }
        }
        i += 1;
    }

    // host_contract_ids_unique.
    let mut i = 0;
    while i < st.host_contracts.len() {
        let mut j = i + 1;
        while j < st.host_contracts.len() {
            if let (Some(a), Some(b)) = (st.host_contracts.get(i), st.host_contracts.get(j)) {
                if a.id == b.id {
                    return violated("host contract ids unique".to_string());
                }
            }
            j += 1;
        }
        i += 1;
    }
    // host_contract_complete: an H# id (by type), a promise and a provider.
    let mut i = 0;
    while i < st.host_contracts.len() {
        if let Some(h) = st.host_contracts.get(i) {
            if h.promise.is_empty() || h.provider.is_empty() {
                return violated(format!(
                    "{}: host contract needs an H# id, a promise, and a provider",
                    h.id
                ));
            }
        }
        i += 1;
    }

    // message_seqs_increasing.
    let mut i = 1;
    while i < st.messages.len() {
        if let (Some(a), Some(b)) = (st.messages.get(i - 1), st.messages.get(i)) {
            if a.seq >= b.seq {
                return violated("message seqs strictly increasing".to_string());
            }
        }
        i += 1;
    }
    // claim_matches_status: pending carries no claim; claimed carries one; a claim counts >= 1.
    let mut i = 0;
    while i < st.messages.len() {
        if let Some(m) = st.messages.get(i) {
            match m.status {
                MessageStatus::Pending => {
                    if m.claim.is_some() {
                        return violated(format!("message #{} pending but carries a claim", m.seq));
                    }
                }
                MessageStatus::Claimed => {
                    if m.claim.is_none() {
                        return violated(format!(
                            "message #{} claimed without a claim time",
                            m.seq
                        ));
                    }
                }
                MessageStatus::Answered => {}
            }
            if let Some(c) = &m.claim {
                if c.count == 0 {
                    return violated(format!("message #{}: claim time and count disagree", m.seq));
                }
            }
        }
        i += 1;
    }

    // client_msg_ids_unique.
    let mut i = 0;
    while i < st.messages.len() {
        let mut j = i + 1;
        while j < st.messages.len() {
            if let (Some(a), Some(b)) = (st.messages.get(i), st.messages.get(j)) {
                if a.client_msg_id == b.client_msg_id {
                    return violated("client_msg_ids unique".to_string());
                }
            }
            j += 1;
        }
        i += 1;
    }

    // counters_match: each counter equals the number of things created with its prefix.
    let mut k = 0;
    while k < ItemKind::ALL.len() {
        if let Some(&kind) = ItemKind::ALL.get(k) {
            let mut n: u64 = 0;
            let mut i = 0;
            while i < st.items.len() {
                if let Some(item) = st.items.get(i) {
                    if item.kind() == kind {
                        n = n.saturating_add(1);
                    }
                }
                i += 1;
            }
            if n != u64::from(st.counters.for_kind(kind)) {
                return violated(format!("counter {} drifted", kind.as_str()));
            }
        }
        k += 1;
    }
    if st.traces.len() as u64 != u64::from(st.counters.t) {
        return violated("trace counter drifted".to_string());
    }
    if st.messages.len() as u64 != st.counters.msg {
        return violated("message counter drifted".to_string());
    }
    Ok(())
}

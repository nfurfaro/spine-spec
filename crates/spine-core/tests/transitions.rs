//! Transition properties the parity corpus checks only indirectly.

use spine_core::*;

fn ts(epoch: i64) -> Timestamp {
    Timestamp {
        iso: format!("t{epoch}"),
        epoch,
    }
}

fn draft() -> Command {
    Command::SetDraft(SetDraft {
        title: "T".into(),
        boundary: Boundary {
            state: "s".into(),
            events: "e".into(),
            effects: "f".into(),
            outside: "o".into(),
        },
        properties: vec![PropertySpec {
            id: None,
            text: "p".into(),
            target_tier: String::new(),
        }],
        taste: vec![],
        fault_model: vec![],
        host_contracts: vec![],
    })
}

fn trace() -> Command {
    Command::PushTrace(PushTrace {
        lens: Lens::EdgeCase,
        title: "x".into(),
        steps: vec!["a".into(), "b".into()],
        expected: "e".into(),
        actual: "a".into(),
        options: vec![
            OptionSpec {
                text: "n".into(),
                ruling: RulingKind::Never,
                recommended: true,
            },
            OptionSpec {
                text: "f".into(),
                ruling: RulingKind::Fine,
                recommended: false,
            },
        ],
        conflict_with: vec![],
    })
}

fn rule(cid: &str) -> Command {
    Command::RuleTrace(RuleTrace {
        trace_id: TraceId::new(1),
        option_index: Some(0),
        text: String::new(),
        client_msg_id: cid.into(),
    })
}

fn run(st: &State, cmds: &[(Command, i64)]) -> State {
    let mut st = st.clone();
    for (c, t) in cmds {
        st = apply(&st, c, &ts(*t)).expect("accepted").0;
    }
    st
}

#[test]
fn rejection_leaves_state_untouched() {
    let st = run(&State::new(), &[(draft(), 0)]);
    let before = st.clone();
    let err = apply(&st, &trace(), &ts(1)).err();
    assert_eq!(
        err,
        Some(SpineError::Rejected(
            "traces are only shown in adversary or audit, not seed".into()
        ))
    );
    assert_eq!(st, before);
}

#[test]
fn duplicates_are_idempotent_and_unpersisted() {
    let st = run(
        &State::new(),
        &[
            (draft(), 0),
            (
                Command::SetPhase(SetPhase {
                    to: Phase::Adversary,
                }),
                1,
            ),
            (trace(), 2),
            (rule("client-0001"), 3),
        ],
    );
    let (again, out) = apply(&st, &rule("client-0001"), &ts(4)).expect("duplicate is not an error");
    assert!(out.duplicate);
    assert_eq!(out.assigned, vec![Assigned::Message(1)]);
    assert_eq!(again, st);
}

#[test]
fn lapsed_claims_are_reclaimed_and_agent_work_renews_leases() {
    let st = run(
        &State::new(),
        &[
            (draft(), 0),
            (
                Command::SetPhase(SetPhase {
                    to: Phase::Adversary,
                }),
                1,
            ),
            (trace(), 2),
            (rule("client-0001"), 3),
            (Command::ClaimMessages, 4),
        ],
    );
    // Last agent work at t=2, claim at t=4: the lease runs from t=4.
    assert!(expired_claims(&st, &ts(4 + LEASE_SECS - 1)).is_empty());
    assert_eq!(expired_claims(&st, &ts(4 + LEASE_SECS)), vec![1]);
    // A bare claim does not renew a lease; agent work does.
    let record = Command::RecordItem(RecordItem {
        kind: RecordKind::Freedom,
        text: "f".into(),
        witness: String::new(),
        trace_id: Some(TraceId::new(1)),
        supersedes: vec![],
    });
    let worked = run(&st, &[(record, 500)]);
    assert!(expired_claims(&worked, &ts(4 + LEASE_SECS)).is_empty());
    assert_eq!(expired_claims(&worked, &ts(500 + LEASE_SECS)), vec![1]);
    let (st2, out) = apply(&st, &Command::ClaimMessages, &ts(4 + LEASE_SECS)).expect("claim");
    assert_eq!(out.claimed, vec![1]);
    assert_eq!(st2.messages[0].claim.as_ref().map(|c| c.count), Some(2));
    assert_eq!(
        program_status(&st2, &ts(4 + LEASE_SECS)).state,
        ProgramState::Working
    );
}

#[test]
fn invariants_catch_a_corrupted_state() {
    let mut st = run(&State::new(), &[(draft(), 0)]);
    assert_eq!(check_invariants(&st), Ok(()));
    st.counters.p = 7;
    assert_eq!(
        check_invariants(&st),
        Err(SpineError::Invariant("counter P drifted".into()))
    );
}

#[test]
fn bridge_gate_and_proved_rules() {
    let st = run(
        &State::new(),
        &[
            (draft(), 0),
            (
                Command::SetPhase(SetPhase {
                    to: Phase::Adversary,
                }),
                1,
            ),
        ],
    );
    let ev = |target, detail: &str| {
        Command::SetEvidence(SetEvidence {
            item_id: ItemId::new(ItemKind::Property, 1),
            target,
            detail: detail.into(),
        })
    };
    let st = run(
        &st,
        &[(
            ev(EvidenceTarget::Spec(SpecLabel::MutantTested), "quint run"),
            2,
        )],
    );
    let err = apply(
        &st,
        &ev(EvidenceTarget::Impl(ImplLabel::DstFuzzed), "x"),
        &ts(3),
    )
    .err()
    .map(|e| e.message().to_string());
    assert_eq!(
        err.as_deref(),
        Some(
            "bridge gate: P1 has a Quint model, so the code must reach itf-conformance against it before claiming DST/fuzzed (it is at none)"
        )
    );
    let st = run(
        &st,
        &[(
            ev(EvidenceTarget::Impl(ImplLabel::ItfConformance), "itf"),
            4,
        )],
    );
    // Non-ASCII digits are not a count: rejected like any other non-number, never an
    // uncaught error (the reference raised ValueError for "²" and accepted "٤").
    for n in ["\u{b2}", "\u{0664}", "\u{ff14}"] {
        let bad = apply(
            &st,
            &ev(
                EvidenceTarget::Impl(ImplLabel::Proved),
                &format!("theorem=a prover=b negative_controls={n} surface=s"),
            ),
            &ts(5),
        );
        assert_eq!(
            bad.err(),
            Some(SpineError::Rejected(format!(
                "impl 'proved' needs negative_controls={MIN_NEGATIVE_CONTROLS} or more that each made the prover fail"
            ))),
            "{n:?}"
        );
    }
    let ok = apply(
        &st,
        &ev(
            EvidenceTarget::Impl(ImplLabel::Proved),
            "theorem=a prover=b negative_controls=4 surface=s",
        ),
        &ts(5),
    );
    assert_eq!(
        ok.map(|(s, _)| s.items[0].impl_evidence),
        Ok(ImplLabel::Proved)
    );
}

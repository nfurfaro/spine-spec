//! spine-core: the pure state machine of spine.
//!
//! No I/O, no clock, no dependencies. Time enters as a [`Timestamp`] the wire layer has parsed.
//! The crate follows the Verus-readiness rules in `DESIGN.md`: `Vec` collections searched with
//! plain loops, no panics on any input (no `unwrap`, unchecked indexing or overflowing
//! arithmetic), exhaustive matches without wildcards, and one named check per invariant.
//!
//! State machines:
//!
//! ```text
//! Phase:   seed -> adversary <-> audit -> persist <-> quint   (findings re-open adversary)
//! Trace:   open -> ruled -> resolved          (at most ONE trace open or ruled)
//! Message: pending -> claimed -> answered     (rulings answer when their trace resolves)
//!          claimed --(claim after the lease lapsed)--> claimed
//! Item:    active -> superseded | retired     (append-only; never deleted)
//! ```

#![forbid(unsafe_code)]
// Rule 3 of "Verus readiness": no panics on any input, enforced mechanically outside tests.
#![cfg_attr(
    not(test),
    deny(
        clippy::unwrap_used,
        clippy::expect_used,
        clippy::panic,
        clippy::indexing_slicing,
        clippy::unreachable,
        clippy::todo,
        clippy::float_arithmetic
    )
)]

mod apply;
pub mod command;
mod error;
pub mod evidence;
mod invariants;
pub mod pyunicode;
pub mod state;
pub mod status;
pub mod types;

pub use apply::{apply, step};
pub use command::*;
pub use error::SpineError;
pub use evidence::{
    MIN_NEGATIVE_CONTROLS, PROVED_DETAIL_KEYS, ProvedDetailProblem, evidence_ceiling,
    proved_detail_problem, v1_evidence_ceiling,
};
pub use invariants::check_invariants;
pub use state::*;
pub use status::{
    BlockedKind, LEASE_SECS, ProgramState, ProgramStatus, expired_claims, lease_expired,
    ledger_status_label, program_status,
};
pub use types::*;

/// Longest title, provider, target tier or evidence label.
pub const MAX_SHORT: usize = 300;
/// Longest free text.
pub const MAX_TEXT: usize = 4_000;
/// Most steps in a trace.
pub const MAX_STEPS: usize = 6;
/// Fewest options a trace offers.
pub const MIN_OPTIONS: usize = 2;
/// Most options a trace offers.
pub const MAX_OPTIONS: usize = 4;
/// Most entries in any list.
pub const MAX_LIST: usize = 64;

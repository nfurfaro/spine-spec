//! Typed errors. Every failure of the core, the wire layer and replay is one of these.

use core::fmt;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SpineError {
    /// Malformed input that failed parsing at the boundary (exit 2).
    Invalid(String),
    /// A well-formed command that is illegal in the current state (exit 1).
    Rejected(String),
    /// The persisted log cannot be replayed faithfully (exit 3). Produced by the wire layer only.
    Corrupt(String),
    /// A structural invariant broke. Always a bug (exit 70).
    Invariant(String),
}

impl SpineError {
    /// The Python exception class name this error corresponds to.
    pub fn kind_name(&self) -> &'static str {
        match self {
            SpineError::Invalid(_) => "SpineInvalid",
            SpineError::Rejected(_) => "SpineRejected",
            SpineError::Corrupt(_) => "SpineCorrupt",
            SpineError::Invariant(_) => "InvariantViolation",
        }
    }

    /// The message an agent reads (Python's `str(exc)`).
    pub fn message(&self) -> &str {
        match self {
            SpineError::Invalid(m)
            | SpineError::Rejected(m)
            | SpineError::Corrupt(m)
            | SpineError::Invariant(m) => m,
        }
    }

    /// The CLI exit code for this error (see `DESIGN.md`, "Exit codes").
    pub fn exit_code(&self) -> i32 {
        match self {
            SpineError::Rejected(_) => 1,
            SpineError::Invalid(_) => 2,
            SpineError::Corrupt(_) => 3,
            SpineError::Invariant(_) => 70,
        }
    }
}

impl fmt::Display for SpineError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.message())
    }
}

impl std::error::Error for SpineError {}

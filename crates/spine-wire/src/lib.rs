//! spine-wire: JSON in, JSON and Markdown out. Pure, no I/O.
//!
//! - [`parse_command`]: untrusted JSON -> typed [`spine_core::Command`] (parse, don't validate).
//! - [`make_entry`], [`encode_entry`], [`replay`], [`Replayer`]: the append-only event log.
//! - [`view`], [`claimed_payload`]: what the browser and the agent read.
//! - [`render_ledger`]: the rendered `ledger.md`.
//! - [`encode_osc7501`]: terminal program-status reports.
//! - [`COMMAND_SPECS`], [`command_spec_json`]: the command reference (`api list|describe`).
//! - [`pyjson`]: Python-compatible `json.loads` / `json.dumps` / `repr`, so every byte the
//!   reference wrote (log lines, CLI output, error messages) is reproduced.
//! - [`parse_timestamp`]: ISO-8601 -> [`spine_core::Timestamp`].

#![forbid(unsafe_code)]

mod ledger;
mod log;
mod osc;
mod parse;
pub mod pyjson;
mod spec;
mod time;
mod view;

pub use ledger::{LedgerFormat, cell, render_ledger, splitlines};
pub use log::{Replayer, SCHEMA_VERSION, encode_entry, make_entry, replay};
pub use osc::{OSC7501_APP, OSC7501_MSG_MAX, OSC7501_TITLE_MAX, base64, encode_osc7501};
pub use parse::{Schema, parse_command, parse_command_opt};
pub use spec::{COMMAND_SPECS, CommandSpec, CommandType, FieldSpec, command_spec_json};
pub use time::{epoch_seconds, parse_timestamp};
pub use view::{allowed_phases, claimed_payload, item_json, message_json, trace_json, view};

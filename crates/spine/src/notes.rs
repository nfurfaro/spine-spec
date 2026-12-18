//! Notes: silent, runtime-only scratch the user keeps beside a trace or item. Never part of the
//! spec and never logged.

use crate::MAX_NOTES;
use crate::error::{Error, Result};
use crate::fsx::{FileLock, read_text, write_private};
use crate::paths::{Paths, exists};
use crate::py::is_note_target;
use serde_json::{Map, Value};
use spine_core::MAX_TEXT;
use spine_core::pyunicode::strip;
use spine_wire::pyjson::{DumpOptions, dumps, loads};

/// `json.dumps(notes, indent=2, sort_keys=True)`.
const NOTES_JSON: DumpOptions = DumpOptions {
    indent: Some(2),
    sort_keys: true,
    ensure_ascii: true,
    item_separator: ",",
    key_separator: ": ",
};

/// The notes, keeping only string values (in file order).
pub fn read_notes(paths: &Paths) -> Result<Map<String, Value>> {
    if !exists(&paths.notes) {
        return Ok(Map::new());
    }
    let text = read_text(&paths.notes)?;
    let raw =
        loads(&text).map_err(|e| Error::uncaught("JSONDecodeError", e.full_message(&text)))?;
    let Value::Object(obj) = raw else {
        return Err(Error::corrupt(format!(
            "{} is not a JSON object",
            paths.notes.display()
        )));
    };
    Ok(obj.into_iter().filter(|(_, v)| v.is_string()).collect())
}

/// Set (or, with blank text, clear) the note on `target`.
pub fn set_note(paths: &Paths, target: Option<&Value>, text: Option<&Value>) -> Result<()> {
    let target = match target {
        Some(Value::String(t)) if is_note_target(t) => t,
        _ => {
            return Err(Error::invalid(
                "note target must be 'draft', a trace id, or an item id",
            ));
        }
    };
    let text = match text {
        Some(Value::String(t)) if t.chars().count() <= MAX_TEXT => t,
        _ => {
            return Err(Error::invalid(format!(
                "note must be a string of at most {MAX_TEXT} characters"
            )));
        }
    };
    let _flock = FileLock::acquire(paths)?;
    let mut notes = read_notes(paths)?;
    if strip(text).is_empty() {
        notes.shift_remove(target);
    } else {
        notes.insert(target.clone(), Value::from(text.clone()));
    }
    if notes.len() > MAX_NOTES {
        return Err(Error::invalid("too many notes"));
    }
    let mut body = dumps(&Value::Object(notes), &NOTES_JSON);
    body.push('\n');
    write_private(&paths.notes, body.as_bytes())
}

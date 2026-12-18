//! Parse, don't validate: untrusted JSON becomes a typed [`Command`] here, once, or is rejected
//! with the reference's exact message. Checks run in the reference's order, so the first problem
//! reported for a given input is the same one.
//!
//! A field that is missing and a field that is `null` are the same thing (Python's `dict.get`),
//! except `options[i].recommended`, where only a missing field defaults to `false`.

use crate::pyjson::{repr_opt, repr_str, repr_strs};
use crate::spec::CommandType;
use serde_json::{Map, Value};
use spine_core::pyunicode;
use spine_core::state::DEFAULT_FAULT_MODEL;
use spine_core::{
    Actor, Boundary, Command, DecisionFields, EvidenceAxis, EvidenceTarget, HostContract, HostId,
    ImplLabel, ItemId, ItemKind, Lens, MAX_LIST, MAX_OPTIONS, MAX_SHORT, MAX_STEPS, MAX_TEXT,
    MIN_OPTIONS, MessageKind, OptionSpec, Phase, PropertySpec, PushTrace, RecordItem, RecordKind,
    ReplyMessage, ResolveMissing, ResolveTrace, RetireItem, RuleTrace, RulingKind, SendKind,
    SendMessage, SetDraft, SetEvidence, SetPhase, SpecLabel, SpineError, SubjectRef, TraceId,
    V1Label,
};

/// The log-entry schema a command belongs to. New commands are always [`Schema::CURRENT`];
/// replay passes each entry's own `v`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Schema {
    /// Single evidence ladder: `set_evidence` has no `axis`.
    V1,
    /// Two evidence axes: `set_evidence` names its axis.
    V2,
}

impl Schema {
    pub const CURRENT: Schema = Schema::V2;

    pub fn number(self) -> u64 {
        match self {
            Schema::V1 => 1,
            Schema::V2 => 2,
        }
    }
}

fn invalid(msg: String) -> SpineError {
    SpineError::Invalid(msg)
}

/// `dict.get(key)`: `None` for a missing key or a JSON `null`.
fn get<'a>(m: &'a Map<String, Value>, key: &str) -> Option<&'a Value> {
    match m.get(key) {
        None | Some(Value::Null) => None,
        Some(v) => Some(v),
    }
}

fn obj<'a>(raw: Option<&'a Value>, what: &str) -> Result<&'a Map<String, Value>, SpineError> {
    match raw {
        Some(Value::Object(m)) => Ok(m),
        _ => Err(invalid(format!("{what} must be a JSON object"))),
    }
}

fn no_extra(raw: &Map<String, Value>, allowed: &[&str], what: &str) -> Result<(), SpineError> {
    let mut extra: Vec<&str> = raw
        .keys()
        .map(String::as_str)
        .filter(|k| !allowed.contains(k))
        .collect();
    if extra.is_empty() {
        return Ok(());
    }
    extra.sort_unstable();
    Err(invalid(format!(
        "{what}: unknown field(s) {}",
        repr_strs(&extra, false)
    )))
}

fn text_full(
    raw: Option<&Value>,
    what: &str,
    max_len: usize,
    allow_empty: bool,
) -> Result<String, SpineError> {
    let s = match raw {
        Some(Value::String(s)) => pyunicode::strip(s),
        _ => return Err(invalid(format!("{what} must be a string"))),
    };
    if s.is_empty() && !allow_empty {
        return Err(invalid(format!("{what} must not be empty")));
    }
    if s.chars().count() > max_len {
        return Err(invalid(format!("{what} exceeds {max_len} characters")));
    }
    if s.contains('\0') {
        return Err(invalid(format!("{what} contains a NUL byte")));
    }
    Ok(s.to_string())
}

fn text(raw: Option<&Value>, what: &str, max_len: usize) -> Result<String, SpineError> {
    text_full(raw, what, max_len, false)
}

fn opt_text(raw: Option<&Value>, what: &str, max_len: usize) -> Result<String, SpineError> {
    match raw {
        None => Ok(String::new()),
        Some(_) => text_full(raw, what, max_len, true),
    }
}

fn text_list(
    raw: Option<&Value>,
    what: &str,
    max_items: usize,
    max_len: usize,
) -> Result<Vec<String>, SpineError> {
    let items = match raw {
        None => return Ok(Vec::new()),
        Some(Value::Array(a)) => a,
        Some(_) => return Err(invalid(format!("{what} must be a list of strings"))),
    };
    if items.len() > max_items {
        return Err(invalid(format!("{what} has more than {max_items} entries")));
    }
    let mut out = Vec::new();
    for (i, x) in items.iter().enumerate() {
        out.push(text(Some(x), &format!("{what}[{i}]"), max_len)?);
    }
    Ok(out)
}

/// `Enum(raw)` with the reference's error: the value must be exactly one of the string values.
fn enum_of<T: Copy>(
    raw: Option<&Value>,
    what: &str,
    all: &[T],
    as_str: fn(T) -> &'static str,
) -> Result<T, SpineError> {
    if let Some(Value::String(s)) = raw {
        if let Some(v) = all.iter().copied().find(|v| as_str(*v) == s) {
            return Ok(v);
        }
    }
    let allowed: Vec<&str> = all.iter().map(|v| as_str(*v)).collect();
    Err(invalid(format!(
        "{what} must be one of: {} (got {})",
        allowed.join(", "),
        repr_opt(raw)
    )))
}

/// `[1-9][0-9]{0,4}` exactly.
fn id_number(s: &str) -> Option<u32> {
    let bytes = s.as_bytes();
    if bytes.is_empty()
        || bytes.len() > 5
        || !bytes.iter().all(u8::is_ascii_digit)
        || bytes[0] == b'0'
    {
        return None;
    }
    s.parse().ok()
}

fn item_kind_of(c: char) -> Option<ItemKind> {
    match c {
        'P' => Some(ItemKind::Property),
        'C' => Some(ItemKind::Constraint),
        'F' => Some(ItemKind::Freedom),
        'M' => Some(ItemKind::Missing),
        'D' => Some(ItemKind::Decision),
        _ => None,
    }
}

// Every pattern below must match the whole string (Python `re.fullmatch`): nothing before or
// after, not even a final "\n".

/// `[PCFMD][1-9][0-9]{0,4}`, whole string.
fn match_item_id(s: &str) -> Option<ItemId> {
    let mut chars = s.chars();
    let kind = item_kind_of(chars.next()?)?;
    let num = id_number(chars.as_str())?;
    Some(ItemId::new(kind, num))
}

/// `T[1-9][0-9]{0,4}`, whole string.
fn match_trace_id(s: &str) -> Option<TraceId> {
    Some(TraceId::new(id_number(s.strip_prefix('T')?)?))
}

/// `H[1-9][0-9]{0,4}`, whole string.
fn match_host_id(s: &str) -> Option<HostId> {
    Some(HostId::new(id_number(s.strip_prefix('H')?)?))
}

fn item_id(raw: Option<&Value>, what: &str) -> Result<ItemId, SpineError> {
    if let Some(Value::String(s)) = raw {
        if let Some(id) = match_item_id(s) {
            return Ok(id);
        }
    }
    Err(invalid(format!(
        "{what} must look like C3 / F1 / P2 / M1 / D4 (got {})",
        repr_opt(raw)
    )))
}

fn item_ids(raw: Option<&Value>, what: &str) -> Result<Vec<ItemId>, SpineError> {
    let items = match raw {
        None => return Ok(Vec::new()),
        Some(Value::Array(a)) if a.len() <= MAX_LIST => a,
        Some(_) => return Err(invalid(format!("{what} must be a list of item IDs"))),
    };
    let mut ids: Vec<ItemId> = Vec::new();
    for (i, x) in items.iter().enumerate() {
        ids.push(item_id(Some(x), &format!("{what}[{i}]"))?);
    }
    for (i, a) in ids.iter().enumerate() {
        if ids[i + 1..].contains(a) {
            return Err(invalid(format!("{what} contains duplicates")));
        }
    }
    Ok(ids)
}

fn trace_id(raw: Option<&Value>, what: &str) -> Result<TraceId, SpineError> {
    if let Some(Value::String(s)) = raw {
        if let Some(id) = match_trace_id(s) {
            return Ok(id);
        }
    }
    Err(invalid(format!(
        "{what} must look like T7 (got {})",
        repr_opt(raw)
    )))
}

/// `[A-Za-z0-9_-]{8,64}`, whole string.
fn client_id(raw: Option<&Value>) -> Result<String, SpineError> {
    if let Some(Value::String(s)) = raw {
        let ok_chars = s
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
        if ok_chars && (8..=64).contains(&s.len()) {
            return Ok(s.clone());
        }
    }
    Err(invalid(
        "client_msg_id must be 8-64 chars of [A-Za-z0-9_-]".to_string(),
    ))
}

fn positive_int(raw: Option<&Value>, what: &str) -> Result<u64, SpineError> {
    match raw.and_then(Value::as_u64) {
        Some(n) if n >= 1 => Ok(n),
        _ => Err(invalid(format!("{what} must be a positive integer"))),
    }
}

fn parse_host_contracts(raw: Option<&Value>) -> Result<Vec<HostContract>, SpineError> {
    let items = match raw {
        None => return Ok(Vec::new()),
        Some(Value::Array(a)) if a.len() <= MAX_LIST => a,
        Some(_) => {
            return Err(invalid(format!(
                "host_contracts must be a list of at most {MAX_LIST} objects"
            )));
        }
    };
    let mut out: Vec<HostContract> = Vec::new();
    for (i, h) in items.iter().enumerate() {
        let what = format!("host_contracts[{i}]");
        let h = obj(Some(h), &what)?;
        no_extra(h, &["id", "promise", "provider", "check"], &what)?;
        let hid = get(h, "id");
        let id = match hid {
            Some(Value::String(s)) => match_host_id(s),
            _ => None,
        };
        let id = match id {
            Some(id) => id,
            None => {
                return Err(invalid(format!(
                    "{what}.id must look like H1 (got {})",
                    repr_opt(hid)
                )));
            }
        };
        out.push(HostContract {
            id,
            promise: text(get(h, "promise"), &format!("{what}.promise"), MAX_TEXT)?,
            provider: text(get(h, "provider"), &format!("{what}.provider"), MAX_SHORT)?,
            check: opt_text(get(h, "check"), &format!("{what}.check"), MAX_TEXT)?,
        });
    }
    for (i, a) in out.iter().enumerate() {
        if out[i + 1..].iter().any(|b| b.id == a.id) {
            return Err(invalid("host_contracts ids must be unique".to_string()));
        }
    }
    Ok(out)
}

fn parse_set_draft(raw: &Map<String, Value>) -> Result<Command, SpineError> {
    no_extra(raw, &CommandType::SetDraft.allowed_fields(), "set_draft")?;
    let b = obj(get(raw, "boundary"), "boundary")?;
    no_extra(b, &["state", "events", "effects", "outside"], "boundary")?;
    let props_raw = match get(raw, "properties") {
        Some(Value::Array(a)) if !a.is_empty() && a.len() <= MAX_LIST => a,
        _ => {
            return Err(invalid(
                "properties must be a non-empty list (ranked, most important first)".to_string(),
            ));
        }
    };
    let mut properties = Vec::new();
    for (i, p) in props_raw.iter().enumerate() {
        let what = format!("properties[{i}]");
        let p = obj(Some(p), &what)?;
        no_extra(p, &["id", "text", "target_tier"], &what)?;
        let id = match get(p, "id") {
            None => None,
            Some(pid) => {
                let id = item_id(Some(pid), &format!("{what}.id"))?;
                if id.kind != ItemKind::Property {
                    return Err(invalid(format!("{what}.id must be a P# id")));
                }
                Some(id)
            }
        };
        properties.push(PropertySpec {
            id,
            text: text(get(p, "text"), &format!("{what}.text"), MAX_TEXT)?,
            target_tier: opt_text(
                get(p, "target_tier"),
                &format!("{what}.target_tier"),
                MAX_SHORT,
            )?,
        });
    }
    let title = text(get(raw, "title"), "title", MAX_SHORT)?;
    let boundary = Boundary {
        state: text(get(b, "state"), "boundary.state", MAX_TEXT)?,
        events: text(get(b, "events"), "boundary.events", MAX_TEXT)?,
        effects: text(get(b, "effects"), "boundary.effects", MAX_TEXT)?,
        outside: text(get(b, "outside"), "boundary.outside", MAX_TEXT)?,
    };
    let taste = text_list(get(raw, "taste"), "taste", MAX_LIST, MAX_TEXT)?;
    let fault_model = match get(raw, "fault_model") {
        None => DEFAULT_FAULT_MODEL.iter().map(|s| s.to_string()).collect(),
        fault => text_list(fault, "fault_model", MAX_LIST, MAX_TEXT)?,
    };
    let host_contracts = parse_host_contracts(get(raw, "host_contracts"))?;
    Ok(Command::SetDraft(SetDraft {
        title,
        boundary,
        properties,
        taste,
        fault_model,
        host_contracts,
    }))
}

fn parse_push_trace(raw: &Map<String, Value>) -> Result<Command, SpineError> {
    no_extra(raw, &CommandType::PushTrace.allowed_fields(), "push_trace")?;
    let steps = text_list(get(raw, "steps"), "steps", MAX_STEPS, MAX_TEXT)?;
    if !(2..=MAX_STEPS).contains(&steps.len()) {
        return Err(invalid(format!(
            "steps must have 2-{MAX_STEPS} entries (shrink the story)"
        )));
    }
    let opts_raw = match get(raw, "options") {
        Some(Value::Array(a)) if (MIN_OPTIONS..=MAX_OPTIONS).contains(&a.len()) => a,
        _ => {
            return Err(invalid(format!(
                "options must have {MIN_OPTIONS}-{MAX_OPTIONS} entries"
            )));
        }
    };
    let mut options = Vec::new();
    for (i, o) in opts_raw.iter().enumerate() {
        let what = format!("options[{i}]");
        let o = obj(Some(o), &what)?;
        no_extra(o, &["text", "ruling", "recommended"], &what)?;
        let recommended = match o.get("recommended") {
            None => false,
            Some(Value::Bool(b)) => *b,
            Some(_) => return Err(invalid(format!("{what}.recommended must be a boolean"))),
        };
        let ruling = enum_of(
            get(o, "ruling"),
            &format!("{what}.ruling"),
            RulingKind::ALL,
            RulingKind::as_str,
        )?;
        if ruling == RulingKind::Other {
            return Err(invalid(
                "options cannot have ruling 'other'; the UI always offers free text".to_string(),
            ));
        }
        options.push(OptionSpec {
            text: text(get(o, "text"), &format!("{what}.text"), MAX_TEXT)?,
            ruling,
            recommended,
        });
    }
    let recs: Vec<usize> = options
        .iter()
        .enumerate()
        .filter(|(_, o)| o.recommended)
        .map(|(i, _)| i)
        .collect();
    if recs.len() > 1 || recs.first().is_some_and(|&i| i != 0) {
        return Err(invalid(
            "at most one option may be recommended, and it must be first".to_string(),
        ));
    }
    Ok(Command::PushTrace(PushTrace {
        lens: enum_of(get(raw, "lens"), "lens", Lens::ALL, Lens::as_str)?,
        title: text(get(raw, "title"), "title", MAX_SHORT)?,
        steps,
        expected: text(get(raw, "expected"), "expected", MAX_TEXT)?,
        actual: text(get(raw, "actual"), "actual", MAX_TEXT)?,
        options,
        conflict_with: item_ids(get(raw, "conflict_with"), "conflict_with")?,
    }))
}

fn parse_rule_trace(raw: &Map<String, Value>) -> Result<Command, SpineError> {
    no_extra(raw, &CommandType::RuleTrace.allowed_fields(), "rule_trace")?;
    let idx = get(raw, "option_index");
    let text = opt_text(get(raw, "text"), "text", MAX_TEXT)?;
    let option_index = match idx {
        None => {
            if text.is_empty() {
                return Err(invalid("a free-text ruling needs text".to_string()));
            }
            None
        }
        Some(v) => match v.as_u64() {
            Some(n) if n < MAX_OPTIONS as u64 => Some(n as u8),
            _ => {
                return Err(invalid(
                    "option_index must be an integer in range".to_string(),
                ));
            }
        },
    };
    Ok(Command::RuleTrace(RuleTrace {
        trace_id: trace_id(get(raw, "trace_id"), "trace_id")?,
        option_index,
        text,
        client_msg_id: client_id(get(raw, "client_msg_id"))?,
    }))
}

const DECISION_FIELDS: [&str; 6] = [
    "subject",
    "chosen",
    "over",
    "reason",
    "flip_condition",
    "scope",
];

fn parse_record_item(raw: &Map<String, Value>) -> Result<Command, SpineError> {
    no_extra(
        raw,
        &CommandType::RecordItem.allowed_fields(),
        "record_item",
    )?;
    let kind = enum_of(get(raw, "kind"), "kind", ItemKind::ALL, ItemKind::as_str)?;
    if kind == ItemKind::Property {
        return Err(invalid(
            "properties are set via set_draft, not record_item".to_string(),
        ));
    }
    let witness = opt_text(get(raw, "witness"), "witness", MAX_TEXT)?;
    if kind == ItemKind::Constraint && witness.is_empty() {
        return Err(invalid(
            "a constraint needs a witness: the minimal trace that shows it matters".to_string(),
        ));
    }
    let record_kind = match kind {
        ItemKind::Decision => {
            let f = obj(get(raw, "fields"), "fields")?;
            no_extra(f, &DECISION_FIELDS, "fields")?;
            let mut vals: Vec<String> = Vec::new();
            for k in DECISION_FIELDS {
                vals.push(opt_text(get(f, k), &format!("fields.{k}"), MAX_TEXT)?);
            }
            let mut it = vals.into_iter();
            let mut next = || it.next().unwrap_or_default();
            let fields = DecisionFields {
                subject: next(),
                chosen: next(),
                over: next(),
                reason: next(),
                flip_condition: next(),
                scope: next(),
            };
            if fields.subject.is_empty() || fields.chosen.is_empty() {
                return Err(invalid(
                    "a decision needs at least fields.subject and fields.chosen".to_string(),
                ));
            }
            RecordKind::Decision(fields)
        }
        ItemKind::Property | ItemKind::Constraint | ItemKind::Freedom | ItemKind::Missing => {
            if get(raw, "fields").is_some() {
                return Err(invalid(
                    "fields is only valid for decisions (kind D)".to_string(),
                ));
            }
            match kind {
                ItemKind::Constraint => RecordKind::Constraint,
                ItemKind::Freedom => RecordKind::Freedom,
                ItemKind::Missing | ItemKind::Property | ItemKind::Decision => RecordKind::Missing,
            }
        }
    };
    let text = text(get(raw, "text"), "text", MAX_TEXT)?;
    let trace = match get(raw, "trace_id") {
        None => None,
        tid => Some(trace_id(tid, "trace_id")?),
    };
    Ok(Command::RecordItem(RecordItem {
        kind: record_kind,
        text,
        witness,
        trace_id: trace,
        supersedes: item_ids(get(raw, "supersedes"), "supersedes")?,
    }))
}

fn parse_send_message(raw: &Map<String, Value>) -> Result<Command, SpineError> {
    no_extra(
        raw,
        &CommandType::SendMessage.allowed_fields(),
        "send_message",
    )?;
    let kind = enum_of(
        get(raw, "kind"),
        "kind",
        MessageKind::ALL,
        MessageKind::as_str,
    )?;
    if kind == MessageKind::Ruling {
        return Err(invalid("rulings are sent with rule_trace".to_string()));
    }
    let ref_raw = get(raw, "ref");
    let mut phase: Option<Phase> = None;
    let mut subject: Option<SubjectRef> = None;
    if let Some(r) = ref_raw {
        if kind == MessageKind::PhaseRequest {
            phase = Some(enum_of(Some(r), "ref", &Phase::ALL, Phase::as_str)?);
        } else if let Some(t) = r.as_str().and_then(match_trace_id) {
            subject = Some(SubjectRef::Trace(t));
        } else if r.as_str() == Some("draft") {
            subject = Some(SubjectRef::Draft);
        } else {
            subject = Some(SubjectRef::Item(item_id(Some(r), "ref")?));
        }
    }
    let send_kind = match kind {
        MessageKind::PhaseRequest => match phase {
            Some(p) => SendKind::PhaseRequest(p),
            None => {
                return Err(invalid(
                    "a phase request needs ref set to the target phase".to_string(),
                ));
            }
        },
        MessageKind::Challenge => SendKind::Challenge(subject),
        MessageKind::Proposal | MessageKind::Ruling => SendKind::Proposal(subject),
    };
    let text = match send_kind {
        SendKind::PhaseRequest(_) => opt_text(get(raw, "text"), "text", MAX_TEXT)?,
        SendKind::Challenge(_) | SendKind::Proposal(_) => text(get(raw, "text"), "text", MAX_TEXT)?,
    };
    Ok(Command::SendMessage(SendMessage {
        kind: send_kind,
        text,
        client_msg_id: client_id(get(raw, "client_msg_id"))?,
    }))
}

fn parse_set_evidence(raw: &Map<String, Value>, schema: Schema) -> Result<Command, SpineError> {
    let item_id = item_id(get(raw, "item_id"), "item_id")?;
    let label = text(get(raw, "label"), "label", MAX_SHORT)?;
    let detail = opt_text(get(raw, "detail"), "detail", MAX_TEXT)?;
    let target = match schema {
        Schema::V1 => {
            no_extra(
                raw,
                &["type", "item_id", "label", "detail"],
                "set_evidence (schema 1)",
            )?;
            match V1Label::parse(&label) {
                Some(l) => EvidenceTarget::V1(l),
                None => {
                    let all: Vec<&str> = V1Label::ALL.iter().map(|l| l.as_str()).collect();
                    return Err(invalid(format!(
                        "label must be one of {}",
                        repr_strs(&all, true)
                    )));
                }
            }
        }
        Schema::V2 => {
            no_extra(
                raw,
                &CommandType::SetEvidence.allowed_fields(),
                "set_evidence",
            )?;
            let axis_raw = get(raw, "axis");
            if axis_raw.is_none() {
                return Err(invalid(
                    "set_evidence needs axis: 'spec' (the Quint model) or 'impl' (the code and its bridge)".to_string(),
                ));
            }
            let axis = enum_of(axis_raw, "axis", EvidenceAxis::ALL, EvidenceAxis::as_str)?;
            let target = match axis {
                EvidenceAxis::Spec => SpecLabel::parse(&label).map(EvidenceTarget::Spec),
                EvidenceAxis::Impl => ImplLabel::parse(&label).map(EvidenceTarget::Impl),
            };
            match target {
                Some(t) => t,
                None => {
                    let all: Vec<&str> = match axis {
                        EvidenceAxis::Spec => SpecLabel::ALL.iter().map(|l| l.as_str()).collect(),
                        EvidenceAxis::Impl => ImplLabel::ALL.iter().map(|l| l.as_str()).collect(),
                    };
                    return Err(invalid(format!(
                        "{} label must be one of {} (got {})",
                        axis.as_str(),
                        repr_strs(&all, true),
                        repr_str(&label)
                    )));
                }
            }
        }
    };
    Ok(Command::SetEvidence(SetEvidence {
        item_id,
        target,
        detail,
    }))
}

/// Parse untrusted JSON into a typed command, enforcing who may issue it.
pub fn parse_command(raw: &Value, actor: Actor, schema: Schema) -> Result<Command, SpineError> {
    parse_command_opt(Some(raw), actor, schema)
}

/// [`parse_command`] for a value that may be absent (a log entry without `cmd`).
pub fn parse_command_opt(
    raw: Option<&Value>,
    actor: Actor,
    schema: Schema,
) -> Result<Command, SpineError> {
    let raw = obj(raw, "command")?;
    let ctype_raw = get(raw, "type");
    // Any value that is not a known command name (a string), including a list or object.
    let ctype = match ctype_raw
        .and_then(Value::as_str)
        .and_then(CommandType::parse)
    {
        Some(t) => t,
        None => {
            return Err(invalid(format!(
                "unknown command type {}",
                repr_opt(ctype_raw)
            )));
        }
    };
    if ctype.actor() != actor {
        return Err(invalid(format!(
            "{} may not issue {}",
            actor.as_str(),
            repr_str(ctype.as_str())
        )));
    }
    match ctype {
        CommandType::SetDraft => parse_set_draft(raw),
        CommandType::PushTrace => parse_push_trace(raw),
        CommandType::RuleTrace => parse_rule_trace(raw),
        CommandType::RecordItem => parse_record_item(raw),
        CommandType::ResolveTrace => {
            no_extra(raw, &ctype.allowed_fields(), "resolve_trace")?;
            Ok(Command::ResolveTrace(ResolveTrace {
                trace_id: trace_id(get(raw, "trace_id"), "trace_id")?,
                items: item_ids(get(raw, "items"), "items")?,
                note: opt_text(get(raw, "note"), "note", MAX_TEXT)?,
            }))
        }
        CommandType::ResolveMissing => {
            no_extra(raw, &ctype.allowed_fields(), "resolve_missing")?;
            Ok(Command::ResolveMissing(ResolveMissing {
                item_id: item_id(get(raw, "item_id"), "item_id")?,
                resolution: text(get(raw, "resolution"), "resolution", MAX_TEXT)?,
            }))
        }
        CommandType::RetireItem => {
            no_extra(raw, &ctype.allowed_fields(), "retire_item")?;
            Ok(Command::RetireItem(RetireItem {
                item_id: item_id(get(raw, "item_id"), "item_id")?,
                reason: text(get(raw, "reason"), "reason", MAX_TEXT)?,
            }))
        }
        CommandType::SetEvidence => parse_set_evidence(raw, schema),
        CommandType::SetPhase => {
            no_extra(raw, &ctype.allowed_fields(), "set_phase")?;
            Ok(Command::SetPhase(SetPhase {
                to: enum_of(get(raw, "to"), "to", &Phase::ALL, Phase::as_str)?,
            }))
        }
        CommandType::SendMessage => parse_send_message(raw),
        CommandType::ClaimMessages => {
            no_extra(raw, &ctype.allowed_fields(), "claim_messages")?;
            Ok(Command::ClaimMessages)
        }
        CommandType::ReplyMessage => {
            no_extra(raw, &ctype.allowed_fields(), "reply_message")?;
            Ok(Command::ReplyMessage(ReplyMessage {
                seq: positive_int(get(raw, "seq"), "seq")?,
                text: text(get(raw, "text"), "text", MAX_TEXT)?,
            }))
        }
    }
}

//! The CLI the agent drives: argument parsing (argparse-compatible where a script can tell) and
//! the subcommands. Every success prints JSON on stdout; every failure prints
//! `{"ok": false, "error": <kind>, "message": ...}` on stderr and exits with a contract code.

use crate::clock::{Clock, SystemClock};
use crate::error::{EXIT_CODES, EXIT_INTERNAL, EXIT_OK, EXIT_TIMEOUT, Error, Result, report};
use crate::fsx::{
    FileLock, read_log_lines, read_text, write_atomic, write_nofollow, write_private,
};
use crate::linksock;
use crate::pair::{Pairing, one_time_link, random_urlsafe};
use crate::paths::{Paths, exists, find_root};
use crate::proc::{pid_alive, py_int_of, run, spawn_thread, terminate};
use crate::py::py_float;
use crate::rex::{Nudger, RexTarget, rex_pane_argv};
use crate::runtime::{Runtime, TerminalStatus};
use crate::server::{Limits, Server};
use crate::status::StatusWriter;
use crate::store::{LedgerStatus, Store, ledger_status};
use serde_json::{Map, Value, json};
use spine_core::{Actor, MessageStatus, SpineError, expired_claims};
use spine_wire::pyjson::{DumpOptions, dumps, loads, repr_str, str_of};
use spine_wire::{
    COMMAND_SPECS, LedgerFormat, claimed_payload, command_spec_json, render_ledger, replay, view,
};
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::io::{self, IsTerminal, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

// ---------------------------------------------------------------------------
// Argument parsing
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Flag,
    Value,
}

struct Opt {
    long: &'static str,
    kind: Kind,
    choices: &'static [&'static str],
    help: &'static str,
}

const fn flag(long: &'static str, help: &'static str) -> Opt {
    Opt {
        long,
        kind: Kind::Flag,
        choices: &[],
        help,
    }
}

const fn value(long: &'static str, help: &'static str) -> Opt {
    Opt {
        long,
        kind: Kind::Value,
        choices: &[],
        help,
    }
}

const fn choice(long: &'static str, choices: &'static [&'static str], help: &'static str) -> Opt {
    Opt {
        long,
        kind: Kind::Value,
        choices,
        help,
    }
}

const ROOT: Opt = value("--root", "repo root (default: nearest .git/.jj above cwd)");
const NAME: Opt = value(
    "--name",
    "which spec, for repos with several (docs/spec/<name>_ledger.md); omit for docs/spec/ledger.md",
);

struct Sub {
    name: &'static str,
    help: &'static str,
    opts: &'static [Opt],
}

const SUBS: [Sub; 11] = [
    Sub {
        name: "serve",
        help: "run the localhost UI",
        opts: &[
            ROOT,
            NAME,
            value("--port", ""),
            flag("--open", "open the browser"),
            flag(
                "--rex-auto",
                "nudge $REX_SESSION/$REX_BLOCK when no waiter is listening",
            ),
            value("--rex-session", ""),
            value("--rex-block", ""),
            flag("--rex-no-enter", ""),
            choice(
                "--status",
                &["auto", "on", "off"],
                "write OSC 7501 program status to this terminal (auto: only when stdout is a terminal)",
            ),
        ],
    },
    Sub {
        name: "pane",
        help: "Rex only: run the server in a terminal split beside this agent's pane, with tab status and nudges",
        opts: &[
            ROOT,
            NAME,
            choice("--split", &["below", "right", "left", "above"], ""),
            value("--ratio", "percent of the split for the spine pane"),
            flag(
                "--open",
                "also open the browser on the machine running the server",
            ),
            flag(
                "--no-nudge",
                "don't type nudges into the agent's pane (use `wait` instead)",
            ),
        ],
    },
    Sub {
        name: "do",
        help: "apply one agent command (or a JSON list of them, each its own transaction)",
        opts: &[
            ROOT,
            NAME,
            value("--json", "command JSON inline"),
            value("--file", "read command JSON from a file (default: stdin)"),
        ],
    },
    Sub {
        name: "inbox",
        help: "show pending browser messages",
        opts: &[
            ROOT,
            NAME,
            flag("--claim", "claim them and print full context"),
        ],
    },
    Sub {
        name: "wait",
        help: "block until the browser sends something, then claim it; ends when the server stops",
        opts: &[ROOT, NAME, value("--timeout", "seconds (0 = forever)")],
    },
    Sub {
        name: "status",
        help: "summarize the session",
        opts: &[ROOT, NAME],
    },
    Sub {
        name: "render",
        help: "write the ledger markdown from the log",
        opts: &[
            ROOT,
            NAME,
            flag(
                "--adopt",
                "overwrite a ledger.md with content not produced by the log",
            ),
        ],
    },
    Sub {
        name: "stop",
        help: "stop the running server",
        opts: &[ROOT, NAME],
    },
    Sub {
        name: "link",
        help: "print a new one-time link to the running server's UI (each link opens one tab)",
        opts: &[ROOT, NAME, flag("--open", "also open it in the browser")],
    },
    Sub {
        name: "api",
        help: "describe the commands `do` accepts: `api list`, `api describe <type>`",
        opts: &[],
    },
    Sub {
        name: "skill",
        help: "print the agent guide this binary ships: `skill show [file]`, `skill list`",
        opts: &[],
    },
];

/// Subcommands that take `{action} [operand]` positionals instead of options:
/// `(name, actions, operand name, operand help)`.
const POSITIONAL_SUBS: [(&str, &[&str], &str, &str); 2] = [
    (
        "api",
        &["list", "describe"],
        "type",
        "command type, for describe",
    ),
    (
        "skill",
        &["show", "list"],
        "file",
        "guide file, for show (default: the main guide)",
    ),
];

fn positional_sub(
    name: &str,
) -> Option<&'static (
    &'static str,
    &'static [&'static str],
    &'static str,
    &'static str,
)> {
    POSITIONAL_SUBS.iter().find(|p| p.0 == name)
}

/// Parsed arguments of one subcommand.
#[derive(Debug, Default)]
pub struct Args {
    pub cmd: String,
    values: BTreeMap<&'static str, String>,
    flags: Vec<&'static str>,
    positionals: Vec<String>,
}

impl Args {
    fn get(&self, long: &str) -> Option<&str> {
        self.values.get(long).map(String::as_str)
    }

    fn has(&self, long: &str) -> bool {
        self.flags.contains(&long)
    }

    /// An `int` option (validated by the parser), or its default.
    fn int(&self, long: &str, default: i128) -> Result<i128> {
        match self.get(long) {
            None => Ok(default),
            Some(v) => crate::py::py_int(v)
                .ok_or_else(|| Error::invariant(format!("{long} was validated as an int"))),
        }
    }

    /// A `float` option (validated by the parser), or its default.
    fn float(&self, long: &str, default: f64) -> Result<f64> {
        match self.get(long) {
            None => Ok(default),
            Some(v) => py_float(v)
                .ok_or_else(|| Error::invariant(format!("{long} was validated as a float"))),
        }
    }
}

enum ArgError {
    Help(String),
    /// `(usage, prog, message)`.
    Usage(String, String, String),
}

fn metavar(o: &Opt) -> String {
    if !o.choices.is_empty() {
        return format!("{{{}}}", o.choices.join(","));
    }
    o.long
        .trim_start_matches('-')
        .replace('-', "_")
        .to_uppercase()
}

fn usage(sub: Option<&Sub>) -> String {
    match sub {
        None => format!(
            "usage: spine [-h] [--version] {{{}}} ...",
            SUBS.iter().map(|s| s.name).collect::<Vec<_>>().join(",")
        ),
        Some(s) if positional_sub(s.name).is_some() => {
            let (actions, operand) = positional_sub(s.name).map_or((&[][..], ""), |p| (p.1, p.2));
            format!(
                "usage: spine {} [-h] {{{}}} [{operand}]",
                s.name,
                actions.join(",")
            )
        }
        Some(s) => {
            let mut parts = vec!["[-h]".to_string()];
            for o in s.opts {
                let shown = match o.kind {
                    Kind::Flag => o.long.to_string(),
                    Kind::Value => format!("{} {}", o.long, metavar(o)),
                };
                if o.long == "--file" {
                    if let Some(last) = parts.last_mut() {
                        *last = format!("{} | {shown}]", last.trim_end_matches(']'));
                        continue;
                    }
                }
                parts.push(format!("[{shown}]"));
            }
            format!("usage: spine {} {}", s.name, parts.join(" "))
        }
    }
}

fn help(sub: Option<&Sub>) -> String {
    let mut out = usage(sub);
    out.push('\n');
    match sub {
        None => {
            out.push_str(
                "\n/spine: live spec-elicitation UI and agent CLI\n\npositional arguments:\n",
            );
            for s in &SUBS {
                out.push_str(&format!("    {:<20}{}\n", s.name, s.help));
            }
        }
        Some(s) => {
            if let Some((_, actions, operand, operand_help)) = positional_sub(s.name) {
                out.push_str(&format!(
                    "\npositional arguments:\n  {{{}}}\n  {operand:<17}{operand_help}\n",
                    actions.join(",")
                ));
            }
        }
    }
    out.push_str("\noptions:\n  -h, --help            show this help message and exit\n");
    if sub.is_none() {
        out.push_str("  --version             show the version and exit\n");
    }
    if let Some(s) = sub {
        for o in s.opts {
            let shown = match o.kind {
                Kind::Flag => o.long.to_string(),
                Kind::Value => format!("{} {}", o.long, metavar(o)),
            };
            out.push_str(&format!("  {shown:<22}{}\n", o.help));
        }
    }
    out
}

/// `-[0-9]+|-[0-9]*\.[0-9]+` (whole string, ASCII digits only): argparse treats these as
/// values, not options.
fn negative_number(s: &str) -> bool {
    let Some(rest) = s.strip_prefix('-') else {
        return false;
    };
    let (int, frac) = match rest.split_once('.') {
        Some((a, b)) => (a, Some(b)),
        None => (rest, None),
    };
    let digits = |t: &str| t.bytes().all(|c| c.is_ascii_digit());
    match frac {
        None => !int.is_empty() && digits(int),
        Some(f) => !f.is_empty() && digits(int) && digits(f),
    }
}

/// Would argparse read `s` as an option string (rather than a value)?
fn looks_like_option(s: &str) -> bool {
    s.starts_with('-') && s.len() > 1 && !negative_number(s) && !s.contains(' ')
}

fn parse_args(argv: &[String]) -> std::result::Result<Args, ArgError> {
    let top_err = |msg: String| ArgError::Usage(usage(None), "spine".to_string(), msg);
    let mut it = argv.iter().peekable();
    let sub = {
        match it.next() {
            None => {
                return Err(top_err(
                    "the following arguments are required: cmd".to_string(),
                ));
            }
            Some(a) if a == "-h" || a == "--help" => return Err(ArgError::Help(help(None))),
            Some(a) if a == "--version" => {
                return Err(ArgError::Help(format!("spine {}\n", crate::VERSION)));
            }
            Some(a) if looks_like_option(a) => {
                return Err(top_err(format!("unrecognized arguments: {a}")));
            }
            Some(a) => match SUBS.iter().find(|s| s.name == a.as_str()) {
                Some(s) => s,
                None => {
                    let names: Vec<String> = SUBS.iter().map(|s| repr_str(s.name)).collect();
                    return Err(top_err(format!(
                        "argument cmd: invalid choice: {} (choose from {})",
                        repr_str(a),
                        names.join(", ")
                    )));
                }
            },
        }
    };
    let err = |msg: String| ArgError::Usage(usage(Some(sub)), format!("spine {}", sub.name), msg);
    let mut args = Args {
        cmd: sub.name.to_string(),
        ..Args::default()
    };
    let mut unknown: Vec<String> = Vec::new();
    let mut only_positionals = false;
    while let Some(a) = it.next() {
        if only_positionals || !looks_like_option(a) {
            if a == "--" && !only_positionals {
                only_positionals = true;
                continue;
            }
            args.positionals.push(a.clone());
            continue;
        }
        if a == "-h" || a == "--help" {
            return Err(ArgError::Help(help(Some(sub))));
        }
        let (name, inline) = match a.split_once('=') {
            Some((n, v)) if a.starts_with("--") => (n, Some(v.to_string())),
            _ => (a.as_str(), None),
        };
        let opt = match sub.opts.iter().find(|o| o.long == name) {
            Some(o) => o,
            None if name.starts_with("--") => {
                let matches: Vec<&'static Opt> = sub
                    .opts
                    .iter()
                    .filter(|o| o.long.starts_with(name))
                    .collect();
                match matches.as_slice() {
                    [o] => *o,
                    [] => {
                        unknown.push(a.clone());
                        continue;
                    }
                    many => {
                        let names: Vec<&str> = many.iter().map(|o| o.long).collect();
                        return Err(err(format!(
                            "ambiguous option: {name} could match {}",
                            names.join(", ")
                        )));
                    }
                }
            }
            None => {
                unknown.push(a.clone());
                continue;
            }
        };
        match opt.kind {
            Kind::Flag => {
                if let Some(v) = inline {
                    return Err(err(format!(
                        "argument {}: ignored explicit argument {}",
                        opt.long,
                        repr_str(&v)
                    )));
                }
                args.flags.push(opt.long);
            }
            Kind::Value => {
                let v = match inline {
                    Some(v) => v,
                    None => match it.peek() {
                        Some(next) if !looks_like_option(next) && next.as_str() != "--" => {
                            it.next().cloned().unwrap_or_default()
                        }
                        Some(_) | None => {
                            return Err(err(format!(
                                "argument {}: expected one argument",
                                opt.long
                            )));
                        }
                    },
                };
                if !opt.choices.is_empty() && !opt.choices.contains(&v.as_str()) {
                    return Err(err(format!(
                        "argument {}: invalid choice: {} (choose from {})",
                        opt.long,
                        repr_str(&v),
                        opt.choices.join(", ")
                    )));
                }
                let other = match opt.long {
                    "--json" => Some("--file"),
                    "--file" => Some("--json"),
                    _ => None,
                };
                if let Some(o) = other {
                    if args.values.contains_key(o) {
                        return Err(err(format!(
                            "argument {}: not allowed with argument {o}",
                            opt.long
                        )));
                    }
                }
                args.values.insert(opt.long, v);
            }
        }
    }
    // Typed options, converted as argparse's `type=` does.
    for (long, kind) in [
        ("--port", "int"),
        ("--ratio", "int"),
        ("--timeout", "float"),
    ] {
        if let Some(v) = args.get(long) {
            let ok = match kind {
                "int" => crate::py::py_int(v).is_some(),
                _ => py_float(v).is_some(),
            };
            if !ok {
                return Err(err(format!(
                    "argument {long}: invalid {kind} value: {}",
                    repr_str(v)
                )));
            }
        }
    }
    if let Some((_, actions, _, _)) = positional_sub(sub.name) {
        let mut pos = args.positionals.clone().into_iter();
        match pos.next() {
            None => {
                return Err(err(
                    "the following arguments are required: action".to_string()
                ));
            }
            Some(a) if actions.contains(&a.as_str()) => {}
            Some(a) => {
                return Err(err(format!(
                    "argument action: invalid choice: {} (choose from {})",
                    repr_str(&a),
                    actions.join(", ")
                )));
            }
        }
        pos.next();
        unknown.extend(pos);
    } else {
        unknown.extend(args.positionals.iter().cloned());
    }
    if !unknown.is_empty() {
        return Err(top_err(format!(
            "unrecognized arguments: {}",
            unknown.join(" ")
        )));
    }
    Ok(args)
}

// ---------------------------------------------------------------------------
// Context and helpers
// ---------------------------------------------------------------------------

/// What the commands need from the outside world.
pub struct Ctx {
    pub clock: Arc<dyn Clock>,
}

impl Ctx {
    pub fn system() -> Ctx {
        Ctx {
            clock: Arc::new(SystemClock),
        }
    }
}

/// The `spine` executable's absolute path, as nudges, the UI and `pane` tell others to run it.
pub fn program_path() -> Result<String> {
    let exe = std::env::current_exe().map_err(|e| Error::io(&e))?;
    Ok(crate::paths::resolve(&exe)?.to_string_lossy().into_owned())
}

fn paths_of(args: &Args) -> Result<Paths> {
    let root = match args.get("--root") {
        Some(r) if !r.is_empty() => PathBuf::from(r),
        Some(_) | None => find_root(&std::env::current_dir().map_err(|e| Error::io(&e))?)?,
    };
    Paths::new(&root, args.get("--name"))
}

/// `print(json.dumps(data, indent=2, ensure_ascii=False))`.
fn emit(data: &Value) -> Result<()> {
    let mut out = dumps(data, &DumpOptions::PRETTY);
    out.push('\n');
    let mut stdout = io::stdout().lock();
    stdout
        .write_all(out.as_bytes())
        .and_then(|()| stdout.flush())
        .map_err(|e| Error::io(&e))
}

/// `server.json`, if it names a live process.
fn server_info(paths: &Paths) -> Result<Option<Map<String, Value>>> {
    if !exists(&paths.server_json) {
        return Ok(None);
    }
    let text = read_text(&paths.server_json)?;
    let info =
        loads(&text).map_err(|e| Error::uncaught("JSONDecodeError", e.full_message(&text)))?;
    let Value::Object(info) = info else {
        return Ok(None);
    };
    if pid_alive(py_int_of(info.get("pid"))?)? {
        Ok(Some(info))
    } else {
        Ok(None)
    }
}

fn key<'a>(m: &'a Map<String, Value>, k: &str) -> Result<&'a Value> {
    m.get(k)
        .ok_or_else(|| Error::uncaught("KeyError", repr_str(k)))
}

fn already_running(paths: &Paths, running: &Map<String, Value>) -> Result<Error> {
    Ok(Error::rejected(format!(
        "a /spine server for {} is already running at {} (pid {}); `{}` prints a one-time link \
         to it",
        paths.ledger_name(),
        str_of(Some(key(running, "url")?)),
        str_of(Some(key(running, "pid")?)),
        paths.command("link")
    )))
}

/// What `status` says about a running server's URL, which carries no key.
fn link_note(paths: &Paths) -> String {
    format!(
        "url has no session key: run `{}` for a one-time link to open",
        paths.command("link")
    )
}

/// What `serve` and `link` say about the link they print.
fn one_time_note(paths: &Paths) -> String {
    format!(
        "url is a one-time link: it opens one browser tab, and expires if not opened within 10 \
         minutes. For another, run `{}`.",
        paths.command("link")
    )
}

fn open_browser(url: &str) -> Result<()> {
    let opener = if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    };
    let child = std::process::Command::new(opener)
        .arg(url)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn();
    // Like `webbrowser.open`, a missing browser is not an error; reap the child when it exits.
    if let Ok(mut c) = child {
        spawn_thread("spine-browser", move || c.wait())?;
    }
    Ok(())
}

/// Run a subcommand; `Ok` carries the exit code.
fn run_command(args: &Args, ctx: &Ctx) -> Result<i32> {
    match args.cmd.as_str() {
        "serve" => cmd_serve(args, ctx),
        "pane" => cmd_pane(args),
        "do" => cmd_do(args, ctx),
        "inbox" => cmd_inbox(args, ctx),
        "wait" => cmd_wait(args, ctx),
        "status" => cmd_status(args, ctx),
        "render" => cmd_render(args),
        "stop" => cmd_stop(args),
        "link" => cmd_link(args),
        "api" => cmd_api(args),
        "skill" => cmd_skill(args),
        other => Err(Error::invariant(format!("unknown subcommand {other}"))),
    }
}

/// The whole CLI: parse, run, report. Returns the process exit code.
pub fn main(argv: &[OsString]) -> i32 {
    let mut args = Vec::with_capacity(argv.len());
    for a in argv {
        match a.to_str() {
            Some(s) => args.push(s.to_string()),
            None => {
                report(&format!(
                    "{}\nspine: error: arguments must be UTF-8\n",
                    usage(None)
                ));
                return 2;
            }
        }
    }
    let parsed = match parse_args(&args) {
        Ok(p) => p,
        Err(ArgError::Help(text)) => {
            let mut out = io::stdout().lock();
            return match out.write_all(text.as_bytes()).and_then(|()| out.flush()) {
                Ok(()) => EXIT_OK,
                Err(_) => EXIT_INTERNAL,
            };
        }
        Err(ArgError::Usage(usage, prog, msg)) => {
            report(&format!("{usage}\n{prog}: error: {msg}\n"));
            return 2;
        }
    };
    match run_command(&parsed, &Ctx::system()) {
        Ok(code) => code,
        Err(e) => {
            let line = json!({"ok": false, "error": e.kind_name(), "message": e.message()});
            report(&format!("{}\n", dumps(&line, &DumpOptions::DEFAULT)));
            e.exit_code()
        }
    }
}

// ---------------------------------------------------------------------------
// Commands
// ---------------------------------------------------------------------------

fn cmd_serve(args: &Args, ctx: &Ctx) -> Result<i32> {
    let paths = paths_of(args)?;
    paths.ensure_runtime()?;
    if let Some(running) = server_info(&paths)? {
        return Err(already_running(&paths, &running)?);
    }
    let session = args.get("--rex-session").unwrap_or("");
    let block = args.get("--rex-block").unwrap_or("");
    let enter = !args.has("--rex-no-enter");
    let rex: Option<Arc<dyn Nudger>> = if !session.is_empty() || !block.is_empty() {
        if session.is_empty() || block.is_empty() {
            return Err(Error::invalid("--rex-session and --rex-block go together"));
        }
        Some(Arc::new(RexTarget::new(session, block, enter)?))
    } else {
        let env = |k: &str| {
            std::env::var_os(k)
                .map(|v| v.to_string_lossy().into_owned())
                .unwrap_or_default()
        };
        let (s, b) = (env("REX_SESSION"), env("REX_BLOCK"));
        if args.has("--rex-auto") && !s.is_empty() && !b.is_empty() {
            Some(Arc::new(RexTarget::new(&s, &b, enter)?))
        } else {
            None
        }
    };
    let mode = args.get("--status").unwrap_or("auto");
    let show_status = mode == "on" || (mode == "auto" && io::stdout().is_terminal());
    let status: Option<Arc<TerminalStatus>> = if show_status {
        let out: Box<dyn Write + Send> = Box::new(io::stdout());
        Some(Arc::new(StatusWriter::new(out, &paths)?))
    } else {
        None
    };
    let runtime = Arc::new(Runtime::new(
        paths.clone(),
        rex,
        status.clone(),
        Arc::clone(&ctx.clock),
        program_path()?,
    ));
    runtime.store.load()?; // fail fast on a corrupt log before binding
    let pairing = Arc::new(Pairing::new(random_urlsafe::<32>()?));
    let server_id = random_urlsafe::<16>()?;
    let port = args.int("--port", 0)?;
    let port = u16::try_from(port)
        .map_err(|_| Error::uncaught("OverflowError", "bind(): port must be 0-65535."))?;
    let server = Server::bind(
        port,
        Arc::clone(&runtime),
        Arc::clone(&pairing),
        server_id.clone(),
        Limits::default(),
    )
    .map_err(|e| Error::io(&e))?;
    let port = server.port();
    let url = format!("http://127.0.0.1:{port}");
    let mut info = Map::new();
    info.insert("pid".into(), Value::from(std::process::id()));
    info.insert("port".into(), Value::from(port));
    info.insert("url".into(), Value::from(url.clone()));
    info.insert(
        "root".into(),
        Value::from(paths.root.to_string_lossy().into_owned()),
    );
    info.insert(
        "name".into(),
        paths.name.clone().map_or(Value::Null, Value::from),
    );
    info.insert("started_at".into(), Value::from(ctx.clock.now().iso));
    let server_json_opts = DumpOptions {
        indent: Some(2),
        ..DumpOptions::DEFAULT
    };
    let server_json_opts = DumpOptions {
        item_separator: ",",
        ..server_json_opts
    };
    let mut on_disk = info.clone();
    on_disk.insert("server_id".into(), Value::from(server_id));
    let mut body = dumps(&Value::Object(on_disk), &server_json_opts);
    body.push('\n');
    let link_listener = {
        // Check and claim under the runtime lock, so of two servers starting at once exactly
        // one writes server.json and the other refuses.
        let _flock = FileLock::acquire(&paths)?;
        if let Some(running) = server_info(&paths)? {
            return Err(already_running(&paths, &running)?);
        }
        // No other thread runs yet, as `linksock::bind` needs.
        let sock = linksock::bind(&paths)?;
        if let Err(e) = write_private(&paths.server_json, body.as_bytes()) {
            return Err(linksock::remove(&paths).err().unwrap_or(e));
        }
        sock
    };
    let stop = Arc::new(AtomicBool::new(false));
    // From here on server.json is ours: whatever fails, it is removed on the way out.
    let served = (|| -> Result<()> {
        let mut shown = info;
        // The token itself is never shown: the link carries a one-time code for it, in the
        // fragment, which browsers never send. `base_url` (also in server.json, as `url`) carries
        // neither.
        let first = one_time_link(&url, &pairing.mint()?);
        shown.insert("url".into(), Value::from(first.clone()));
        shown.insert("link".into(), Value::from(one_time_note(&paths)));
        shown.insert("base_url".into(), Value::from(url.clone()));
        shown.insert(
            "log".into(),
            Value::from(paths.log.to_string_lossy().into_owned()),
        );
        shown.insert(
            "ledger".into(),
            Value::from(paths.ledger.to_string_lossy().into_owned()),
        );
        shown.insert("rex_configured".into(), Value::from(runtime.rex.is_some()));
        emit(&Value::Object(shown))?;
        for sig in [signal_hook::consts::SIGTERM, signal_hook::consts::SIGINT] {
            signal_hook::flag::register(sig, Arc::clone(&stop)).map_err(|e| Error::io(&e))?;
        }
        let watcher = Arc::clone(&runtime);
        spawn_thread("spine-watch", move || {
            if let Err(e) = watcher.watch() {
                // As a Python thread dies: reported, and the server keeps serving without it.
                report(&format!(
                    "Exception in thread watch:\n{}: {}\n",
                    e.kind_name(),
                    e.message()
                ));
            }
        })?;
        let (minter, link_stop, base) = (Arc::clone(&pairing), Arc::clone(&stop), url.clone());
        let link_cmd = paths.command("link");
        spawn_thread("spine-link", move || {
            if let Err(e) = linksock::serve(&link_listener, &minter, &base, &link_stop) {
                // `spine link` stops working; the server and its open tabs carry on.
                report(&format!(
                    "[spine] the link socket failed, so `{}` won't work until a restart: {}\n",
                    link_cmd,
                    crate::error::py_os_error(&e).1
                ));
            }
        })?;
        if args.has("--open") {
            // The opener's argv (visible to `ps`) carries a code that is spent once the tab opens.
            open_browser(&first)?;
        }
        server.serve(&stop).map_err(|e| Error::io(&e))
    })();
    runtime.stop();
    drop(server);
    let mut result = served;
    if let Some(s) = &status {
        // done/error records outlive the process; clear ours on a clean stop
        result = result.and(s.close());
    }
    // server.json was ours until now, so link.sock is too.
    let cleanup = linksock::remove(&paths).and(remove_own_server_json(&paths));
    result.and(cleanup)?;
    Ok(EXIT_OK)
}

fn cmd_link(args: &Args) -> Result<i32> {
    let paths = paths_of(args)?;
    if server_info(&paths)?.is_none() {
        return Err(Error::rejected(format!(
            "no /spine server is running for {}; start one with `{}`",
            paths.ledger_name(),
            paths.command("serve")
        )));
    }
    let link = linksock::request(&paths)?;
    if args.has("--open") {
        open_browser(&link)?;
    }
    emit(&json!({"ok": true, "url": link, "link": one_time_note(&paths)}))?;
    Ok(EXIT_OK)
}

/// Remove server.json if it still names this process.
fn remove_own_server_json(paths: &Paths) -> Result<()> {
    let text = match std::fs::read(&paths.server_json) {
        Ok(b) => crate::py::universal_newlines(crate::error::decode_utf8(b)?),
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(Error::io_at(&e, &paths.server_json)),
    };
    let v = loads(&text).map_err(|e| Error::uncaught("JSONDecodeError", e.full_message(&text)))?;
    let Value::Object(m) = v else {
        return Err(Error::uncaught(
            "AttributeError",
            "object has no attribute 'get'",
        ));
    };
    let ours = m
        .get("pid")
        .and_then(Value::as_f64)
        .is_some_and(|p| p == f64::from(std::process::id()));
    if ours {
        remove_if_exists(&paths.server_json)?;
    }
    Ok(())
}

fn remove_if_exists(p: &Path) -> Result<()> {
    match std::fs::remove_file(p) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(Error::io_at(&e, p)),
    }
}

fn cmd_pane(args: &Args) -> Result<i32> {
    let paths = paths_of(args)?;
    let env = |k: &str| {
        std::env::var_os(k)
            .map(|v| v.to_string_lossy().into_owned())
            .unwrap_or_default()
    };
    let (session, block) = (env("REX_SESSION"), env("REX_BLOCK"));
    if session.is_empty() || block.is_empty() {
        return Err(Error::invalid(format!(
            "`pane` needs Rex ($REX_SESSION and $REX_BLOCK are unset). Elsewhere, run \
             `{} --status on` in a terminal of your own: any terminal that supports OSC 7501 \
             shows its status, and the rest ignore it.",
            paths.command("serve")
        )));
    }
    if let Some(running) = server_info(&paths)? {
        return Err(already_running(&paths, &running)?);
    }
    let ratio = args.int("--ratio", 30)?;
    let nudge = !args.has("--no-nudge");
    let argv = rex_pane_argv(
        &paths,
        &session,
        &block,
        args.get("--split").unwrap_or("below"),
        ratio,
        args.has("--open"),
        nudge,
        &program_path()?,
    )?;
    let res = run(&argv, Duration::from_secs(15), true)
        .map_err(|e| Error::rejected(format!("rex split failed: {}", e.0)))?;
    let stdout = crate::error::decode_utf8(res.stdout)?;
    let stderr = crate::error::decode_utf8(res.stderr)?;
    if res.returncode != 0 {
        let detail = if stderr.is_empty() { &stdout } else { &stderr };
        return Err(Error::rejected(format!(
            "rex split exited {}: {}",
            res.returncode,
            spine_core::pyunicode::strip(detail)
        )));
    }
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut info = server_info(&paths)?;
    while info.is_none() && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(200));
        info = server_info(&paths)?;
    }
    let Some(info) = info else {
        return Err(Error::rejected(
            "the spine pane opened but its server didn't start within 10s; look at the pane for the error",
        ));
    };
    let created = match loads(&stdout) {
        Ok(v) => v,
        // Shown as-is: rex's own report of the block it made.
        Err(_) => Value::from(spine_core::pyunicode::strip(&stdout)),
    };
    let mut out = Map::new();
    out.insert("ok".into(), Value::Bool(true));
    out.insert("url".into(), key(&info, "url")?.clone());
    out.insert(
        "link".into(),
        Value::from(if args.has("--open") {
            format!(
                "a one-time link was printed in the spine pane and opened in the browser; `url` \
                 has no key. For another tab, run `{}`.",
                paths.command("link")
            )
        } else {
            format!(
                "`url` has no key: run `{}` for a one-time link to open (the spine pane also \
                 printed one)",
                paths.command("link")
            )
        }),
    );
    out.insert("pid".into(), key(&info, "pid")?.clone());
    out.insert("rex".into(), created);
    out.insert("nudges".into(), Value::Bool(nudge));
    emit(&Value::Object(out))?;
    Ok(EXIT_OK)
}

fn read_command_arg(args: &Args) -> Result<Value> {
    let src = if let Some(j) = args.get("--json") {
        j.to_string()
    } else if let Some(f) = args.get("--file") {
        read_text(Path::new(f))?
    } else {
        let mut buf = Vec::new();
        io::stdin()
            .read_to_end(&mut buf)
            .map_err(|e| Error::io(&e))?;
        crate::error::decode_utf8(buf)?
    };
    loads(&src).map_err(|e| {
        Error::invalid(format!(
            "command is not valid JSON: {}",
            e.full_message(&src)
        ))
    })
}

fn rewrap(e: Error, prefix: &str) -> Error {
    let msg = |m: &str| format!("{prefix}{m}");
    match e {
        Error::Spine(SpineError::Invalid(m)) => Error::Spine(SpineError::Invalid(msg(&m))),
        Error::Spine(SpineError::Rejected(m)) => Error::Spine(SpineError::Rejected(msg(&m))),
        Error::Spine(SpineError::Corrupt(m)) => Error::Spine(SpineError::Corrupt(msg(&m))),
        Error::Spine(SpineError::Invariant(m)) => Error::Spine(SpineError::Invariant(msg(&m))),
        other @ Error::Uncaught { .. } => other,
    }
}

fn cmd_do(args: &Args, ctx: &Ctx) -> Result<i32> {
    let paths = paths_of(args)?;
    let store = Store::new(paths);
    let raw = read_command_arg(args)?;
    let batch: Vec<Value> = match raw {
        Value::Array(items) => items,
        other @ (Value::Null
        | Value::Bool(_)
        | Value::Number(_)
        | Value::String(_)
        | Value::Object(_)) => vec![other],
    };
    let mut results: Vec<Value> = Vec::new();
    for (n, item) in batch.iter().enumerate() {
        let (state, out) = store
            .transact(Actor::Agent, Some(item), &ctx.clock.now())
            .map_err(|e| {
                // Earlier commands in the batch are already committed; say exactly where it stopped.
                rewrap(
                    e,
                    &format!(
                        "command {n} of {} failed ({} applied): ",
                        batch.len(),
                        results.len()
                    ),
                )
            })?;
        let mut r = Map::new();
        let ty = match item {
            Value::Object(m) => m.get("type").cloned().unwrap_or(Value::Null),
            Value::Null
            | Value::Bool(_)
            | Value::Number(_)
            | Value::String(_)
            | Value::Array(_) => Value::Null,
        };
        r.insert("type".into(), ty);
        r.insert(
            "assigned".into(),
            Value::Array(
                out.assigned
                    .iter()
                    .map(|a| Value::from(a.to_string()))
                    .collect(),
            ),
        );
        if !out.claimed.is_empty() {
            r.insert("claimed".into(), claimed_payload(&state, &out.claimed));
        }
        results.push(Value::Object(r));
    }
    let (_, state) = store.load()?;
    let live = state.current_trace().map(|t| Value::from(t.id.to_string()));
    let mut out = Map::new();
    out.insert("ok".into(), Value::Bool(true));
    out.insert("results".into(), Value::Array(results));
    out.insert("phase".into(), Value::from(state.phase.as_str()));
    out.insert("current_trace".into(), live.unwrap_or(Value::Null));
    emit(&Value::Object(out))?;
    Ok(EXIT_OK)
}

fn claim_command() -> Value {
    json!({"type": "claim_messages"})
}

/// A field of `view()` output (always present: a missing one is a bug).
fn view_field<'a>(v: &'a Value, k: &str) -> Result<&'a Value> {
    v.get(k)
        .ok_or_else(|| Error::invariant(format!("view() has {k:?}")))
}

fn view_list<'a>(v: &'a Value, k: &str) -> Result<&'a Vec<Value>> {
    view_field(v, k)?
        .as_array()
        .ok_or_else(|| Error::invariant(format!("view()[{k:?}] is a list")))
}

fn messages_where(v: &Value, keep: impl Fn(&Value) -> bool) -> Result<Value> {
    let msgs = view_list(v, "messages")?;
    Ok(Value::Array(
        msgs.iter().filter(|m| keep(m)).cloned().collect(),
    ))
}

fn seq_in(m: &Value, seqs: &[u64]) -> bool {
    m["seq"].as_u64().is_some_and(|s| seqs.contains(&s))
}

fn cmd_inbox(args: &Args, ctx: &Ctx) -> Result<i32> {
    let paths = paths_of(args)?;
    let store = Store::new(paths);
    if args.has("--claim") {
        let (state, out) =
            store.transact(Actor::Agent, Some(&claim_command()), &ctx.clock.now())?;
        emit(&claimed_payload(&state, &out.claimed))?;
    } else {
        let (_, state) = store.load()?;
        let now = ctx.clock.now();
        let v = view(&state, Some(&now));
        let pending: Vec<u64> = state
            .messages
            .iter()
            .filter(|m| m.status == MessageStatus::Pending)
            .map(|m| m.seq)
            .collect();
        let expired = expired_claims(&state, &now);
        let mut out = Map::new();
        out.insert(
            "pending".into(),
            messages_where(&v, |m| seq_in(m, &pending))?,
        );
        out.insert(
            "lapsed_claims".into(),
            messages_where(&v, |m| seq_in(m, &expired))?,
        );
        emit(&Value::Object(out))?;
    }
    Ok(EXIT_OK)
}

/// The `wait` heartbeat file, removed however `wait` ends.
struct Beat(PathBuf);

impl Drop for Beat {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// How long a `wait` with no `--timeout` keeps going when it has never seen a server: long enough
/// for a `serve` started just before it to come up.
const NO_SERVER_GRACE: Duration = Duration::from_secs(10);

fn cmd_wait(args: &Args, ctx: &Ctx) -> Result<i32> {
    let paths = paths_of(args)?;
    paths.ensure_runtime()?;
    let store = Store::new(paths.clone());
    let pid = std::process::id();
    let beat = Beat(paths.waiters.join(format!("{pid}.json")));
    let timeout = args.float("--timeout", 0.0)?;
    let start = Instant::now();
    let interrupted = Arc::new(AtomicBool::new(false));
    signal_hook::flag::register(signal_hook::consts::SIGINT, Arc::clone(&interrupted))
        .map_err(|e| Error::io(&e))?;
    let mut saw_server = false;
    loop {
        write_nofollow(&beat.0, format!("{{\"pid\": {pid}}}").as_bytes(), 0o666)?;
        let (_, state) = store.load()?;
        let now = ctx.clock.now();
        let pending = state
            .messages
            .iter()
            .any(|m| m.status == MessageStatus::Pending);
        if pending || !expired_claims(&state, &now).is_empty() {
            let (state, out) =
                store.transact(Actor::Agent, Some(&claim_command()), &ctx.clock.now())?;
            if !out.claimed.is_empty() {
                emit(&claimed_payload(&state, &out.claimed))?;
                return Ok(EXIT_OK);
            }
        }
        // Only the browser sends messages, and only through the server. Once a server this wait
        // saw is gone, or none appeared for an unbounded wait, nothing more can arrive (claims
        // that had already lapsed were taken above): report it instead of waiting forever.
        let serving = server_info(&paths)?.is_some();
        saw_server |= serving;
        let never_came = timeout == 0.0 && start.elapsed() >= NO_SERVER_GRACE;
        if !serving && (saw_server || never_came) {
            let note = if saw_server {
                format!(
                    "the server stopped while waiting: the session has ended, so do not wait \
                     again; `{}` starts a new one",
                    paths.command("serve")
                )
            } else {
                format!(
                    "no server is running, so nothing can arrive; start one with `{}` before \
                     waiting",
                    paths.command("serve")
                )
            };
            emit(&json!({"stopped": true, "messages": [], "note": note}))?;
            return Ok(EXIT_OK);
        }
        // `if args.timeout`: 0 waits forever (NaN, being truthy, never elapses).
        if timeout != 0.0 && start.elapsed().as_secs_f64() >= timeout {
            emit(&json!({"timeout": true, "messages": []}))?;
            return Ok(EXIT_TIMEOUT);
        }
        for _ in 0..10 {
            thread::sleep(Duration::from_millis(25));
            if interrupted.load(Ordering::SeqCst) {
                // Like Python's KeyboardInterrupt: the heartbeat is removed, status 130.
                drop(beat);
                return Ok(130);
            }
        }
    }
}

fn cmd_status(args: &Args, ctx: &Ctx) -> Result<i32> {
    let paths = paths_of(args)?;
    let (lines, state) = Store::new(paths.clone()).load()?;
    let v = view(&state, Some(&ctx.clock.now()));
    let live = state
        .current_trace()
        .map(|t| json!({"id": t.id.to_string(), "status": t.status.as_str(), "title": t.title}));
    let msgs = view_list(&v, "messages")?;
    let with_status =
        |s: &str| -> Vec<Value> { msgs.iter().filter(|m| m["status"] == s).cloned().collect() };
    let claimed: Vec<Value> = with_status("claimed")
        .iter()
        .map(|m| m["seq"].clone())
        .collect();
    let active: Vec<Value> = view_list(&v, "items")?
        .iter()
        .filter(|i| i["status"] == "active")
        .map(|i| json!({"id": i["id"], "text": i["text"]}))
        .collect();
    let field = |k: &str| view_field(&v, k).cloned();
    let mut out = Map::new();
    out.insert("title".into(), field("title")?);
    out.insert("phase".into(), field("phase")?);
    out.insert("allowed_phases".into(), field("allowed_phases")?);
    out.insert("status".into(), field("status_label")?);
    out.insert("evidence_ceiling".into(), field("evidence_ceiling")?);
    out.insert("current_trace".into(), live.unwrap_or(Value::Null));
    out.insert(
        "pending_messages".into(),
        Value::Array(with_status("pending")),
    );
    out.insert("claimed_unanswered".into(), Value::Array(claimed));
    out.insert("lapsed_claims".into(), field("expired_claims")?);
    out.insert("active_items".into(), Value::Array(active));
    out.insert(
        "ledger".into(),
        ledger_status(&paths, &lines, &state)?.to_json(&paths),
    );
    out.insert("log_entries".into(), Value::from(lines.len()));
    out.insert(
        "server".into(),
        server_info(&paths)?.map_or(Value::Null, |mut s| {
            s.insert("link".into(), Value::from(link_note(&paths)));
            Value::Object(s)
        }),
    );
    emit(&Value::Object(out))?;
    Ok(EXIT_OK)
}

fn cmd_render(args: &Args) -> Result<i32> {
    let paths = paths_of(args)?;
    let (status, n) = {
        let _flock = FileLock::acquire(&paths)?;
        let lines = read_log_lines(&paths.log)?;
        let state = replay(&lines)?;
        let status = ledger_status(&paths, &lines, &state)?;
        if status == LedgerStatus::Foreign && !args.has("--adopt") {
            return Err(Error::rejected(format!(
                "{} has content that no log entry produced (hand edits, or it predates /spine). \
                 Import what matters as commands (e.g. record_item kind D for decisions), then rerun with --adopt.",
                paths.ledger.display()
            )));
        }
        let text = render_ledger(&state, &paths.log_name(), LedgerFormat::CURRENT);
        std::fs::create_dir_all(&paths.spec_dir).map_err(|e| Error::io_at(&e, &paths.spec_dir))?;
        // A unique temp file created with O_EXCL|O_NOFOLLOW, then renamed: nothing planted at
        // a predictable temp path is written through. 0666 before the umask, as before.
        write_atomic(&paths.ledger, text.as_bytes(), 0o666)?;
        (status, lines.len())
    };
    emit(&json!({
        "ok": true,
        "ledger": paths.ledger.to_string_lossy(),
        "was": status.as_str(),
        "log_entries": n,
    }))?;
    Ok(EXIT_OK)
}

fn cmd_stop(args: &Args) -> Result<i32> {
    let paths = paths_of(args)?;
    let no_server = || emit(&json!({"ok": true, "stopped": false, "reason": "no running server"}));
    if !exists(&paths.server_json) {
        no_server()?;
        return Ok(EXIT_OK);
    }
    // Under the runtime lock, so a server starting now can't have its fresh server.json removed.
    let _flock = FileLock::acquire(&paths)?;
    let Some(info) = server_info(&paths)? else {
        no_server()?;
        return Ok(EXIT_OK);
    };
    let pid = key(&info, "pid")?;
    // The pid may have been reused by an unrelated process (the server died without cleaning
    // up): signal only a process that answers on the recorded port with the recorded id.
    if !server_answers(&info) {
        remove_if_exists(&paths.server_json)?;
        emit(&json!({
            "ok": true,
            "stopped": false,
            "pid": pid,
            "reason": "stale server.json: nothing answered as this spine server on its port, so \
                       nothing was signalled; removed it",
        }))?;
        return Ok(EXIT_OK);
    }
    let pid_n = py_int_of(Some(pid))?;
    terminate(pid_n)?;
    // Still under the lock (the server's shutdown never takes it): return only once the server
    // has finished, so a caller that looks right after sees no server.json.
    if !wait_for_shutdown(&paths, pid_n, STOP_WAIT)? {
        return Err(Error::rejected(format!(
            "signalled the server (pid {pid_n}) but it had not shut down within {}s; \
             server.json is still there",
            STOP_WAIT.as_secs()
        )));
    }
    emit(&json!({"ok": true, "stopped": true, "pid": pid}))?;
    Ok(EXIT_OK)
}

/// How long `stop` waits for a signalled server to shut down.
const STOP_WAIT: Duration = Duration::from_secs(5);

/// Wait up to `limit` for the signalled server to finish: removing server.json is the last thing
/// `serve` does, after closing its listener. A server that died without removing it (the pid is
/// gone) leaves a stale file, which is removed here. False if neither happened in time.
fn wait_for_shutdown(paths: &Paths, pid: i128, limit: Duration) -> Result<bool> {
    let deadline = Instant::now() + limit;
    loop {
        if !exists(&paths.server_json) {
            return Ok(true);
        }
        if !pid_alive(pid)? {
            remove_if_exists(&paths.server_json)?;
            return Ok(true);
        }
        if Instant::now() >= deadline {
            return Ok(false);
        }
        thread::sleep(Duration::from_millis(20));
    }
}

/// Whether the server recorded in `info` answers `GET /server-id` on its port with its
/// `server_id`. Anything else (no id recorded, nothing listening, another program, a timeout)
/// is "no".
fn server_answers(info: &Map<String, Value>) -> bool {
    let Some(want) = info.get("server_id").and_then(Value::as_str) else {
        return false;
    };
    let Some(port) = info
        .get("port")
        .and_then(Value::as_u64)
        .and_then(|p| u16::try_from(p).ok())
        .filter(|p| *p != 0)
    else {
        return false;
    };
    let timeout = Duration::from_secs(2);
    let addr = std::net::SocketAddr::from(([127, 0, 0, 1], port));
    let Ok(mut s) = std::net::TcpStream::connect_timeout(&addr, timeout) else {
        return false;
    };
    let req =
        format!("GET /server-id HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n");
    let sent = s
        .set_read_timeout(Some(timeout))
        .and_then(|()| s.set_write_timeout(Some(timeout)))
        .and_then(|()| s.write_all(req.as_bytes()));
    if sent.is_err() {
        return false;
    }
    let mut raw = Vec::new();
    if (&mut s).take(64 * 1024).read_to_end(&mut raw).is_err() {
        return false;
    }
    let text = String::from_utf8_lossy(&raw);
    let Some((head, body)) = text.split_once("\r\n\r\n") else {
        return false;
    };
    if !head.starts_with("HTTP/1.1 200 ") {
        return false;
    }
    let Ok(Value::Object(m)) = loads(body) else {
        return false;
    };
    m.get("server_id")
        .and_then(Value::as_str)
        .is_some_and(|got| crate::py::compare_digest(got.as_bytes(), want.as_bytes()))
}

fn cmd_api(args: &Args) -> Result<i32> {
    let mut pos = args.positionals.iter();
    let action = pos.next().map(String::as_str).unwrap_or("");
    let ty = pos.next();
    if action == "list" {
        if ty.is_some_and(|t| !t.is_empty()) {
            return Err(Error::invalid(
                "`api list` takes no command type; use `api describe <type>`",
            ));
        }
        let commands: Vec<Value> = COMMAND_SPECS
            .iter()
            .map(|s| {
                json!({"type": s.ty.as_str(), "actor": s.actor, "phases": s.phases, "summary": s.summary})
            })
            .collect();
        let mut codes = Map::new();
        for (code, meaning) in EXIT_CODES {
            codes.insert(code.to_string(), Value::from(meaning));
        }
        emit(&json!({"commands": commands, "exit_codes": codes}))?;
        return Ok(EXIT_OK);
    }
    let found = ty.and_then(|t| COMMAND_SPECS.iter().find(|s| s.ty.as_str() == t.as_str()));
    let Some(spec) = found else {
        let shown = ty.map_or_else(|| "None".to_string(), |t| repr_str(t));
        return Err(Error::invalid(format!(
            "unknown command type {shown}; `api list` shows them"
        )));
    };
    emit(&command_spec_json(spec))?;
    Ok(EXIT_OK)
}

/// `skill list`: the embedded guide files as JSON. `skill show [file]`: one file's text, as is
/// (the one command whose success output is not JSON, so it can be read or redirected directly).
fn cmd_skill(args: &Args) -> Result<i32> {
    let mut pos = args.positionals.iter();
    let action = pos.next().map(String::as_str).unwrap_or("");
    let file = pos.next().map(String::as_str).filter(|f| !f.is_empty());
    if action == "list" {
        if file.is_some() {
            return Err(Error::invalid(
                "`skill list` takes no file; use `skill show <file>`",
            ));
        }
        let files: Vec<Value> = crate::guide::FILES
            .iter()
            .map(|f| json!({"path": f.path, "summary": f.summary, "bytes": f.text.len()}))
            .collect();
        emit(&json!({
            "version": crate::VERSION,
            "main": crate::guide::MAIN,
            "show": "spine skill show <path>",
            "files": files,
        }))?;
        return Ok(EXIT_OK);
    }
    let path = file.unwrap_or(crate::guide::MAIN);
    let Some(found) = crate::guide::find(path) else {
        return Err(Error::invalid(format!(
            "unknown guide file {}; `skill list` shows them",
            repr_str(path)
        )));
    };
    let mut stdout = io::stdout().lock();
    stdout
        .write_all(found.text.as_bytes())
        .and_then(|()| stdout.flush())
        .map_err(|e| Error::io(&e))?;
    Ok(EXIT_OK)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(args: &[&str]) -> std::result::Result<Args, String> {
        let v: Vec<String> = args.iter().map(|s| s.to_string()).collect();
        parse_args(&v).map_err(|e| match e {
            ArgError::Help(_) => "help".to_string(),
            ArgError::Usage(_, _, m) => m,
        })
    }

    #[test]
    fn argparse_compatibility() {
        let a = p(&["do", "--json", "{}", "--ro=/x"]).unwrap();
        assert_eq!((a.get("--json"), a.get("--root")), (Some("{}"), Some("/x")));
        assert_eq!(
            p(&["do", "--json", "{}", "--file", "f"]).unwrap_err(),
            "argument --file: not allowed with argument --json"
        );
        assert_eq!(
            p(&["serve", "--port", "x"]).unwrap_err(),
            "argument --port: invalid int value: 'x'"
        );
        assert!(
            p(&["serve", "--r", "x"])
                .unwrap_err()
                .starts_with("ambiguous option: --r could match")
        );
        assert_eq!(
            p(&["wait", "--timeout", "-1"]).unwrap().get("--timeout"),
            Some("-1")
        );
        assert_eq!(
            p(&["do", "--json"]).unwrap_err(),
            "argument --json: expected one argument"
        );
        assert_eq!(
            p(&["api"]).unwrap_err(),
            "the following arguments are required: action"
        );
        assert_eq!(
            p(&["api", "describe", "push_trace"])
                .unwrap()
                .positionals
                .len(),
            2
        );
        assert_eq!(
            p(&["status", "extra"]).unwrap_err(),
            "unrecognized arguments: extra"
        );
        assert_eq!(
            p(&["render", "--adopt=1"]).unwrap_err(),
            "argument --adopt: ignored explicit argument '1'"
        );
        assert_eq!(
            p(&[]).unwrap_err(),
            "the following arguments are required: cmd"
        );
        assert_eq!(p(&["do", "-h"]).unwrap_err(), "help");
        assert_eq!(p(&["--version"]).unwrap_err(), "help");
        assert_eq!(
            p(&["skill"]).unwrap_err(),
            "the following arguments are required: action"
        );
        assert_eq!(
            p(&["skill", "describe"]).unwrap_err(),
            "argument action: invalid choice: 'describe' (choose from show, list)"
        );
        assert_eq!(
            p(&["skill", "show", "a", "b"]).unwrap_err(),
            "unrecognized arguments: b"
        );
        assert_eq!(
            usage(SUBS.iter().find(|s| s.name == "api")),
            "usage: spine api [-h] {list,describe} [type]"
        );
        // Negative numbers are ASCII digits only (Python's `\d` took any Unicode digit).
        assert!(negative_number("-3") && negative_number("-.5") && negative_number("-1.25"));
        for s in ["-\u{663}", "-\u{ff14}", "-\u{b2}", "-", "-.", "-1.", "-3\n"] {
            assert!(!negative_number(s), "{s:?}");
        }
        assert_eq!(
            p(&["wait", "--timeout", "-\u{663}"]).unwrap_err(),
            "argument --timeout: expected one argument"
        );
        assert!(
            p(&["serve", "--status", "maybe"])
                .unwrap_err()
                .contains("invalid choice")
        );
    }
}

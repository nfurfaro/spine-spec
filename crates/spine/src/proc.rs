//! Processes: running a child with a timeout (`subprocess.run`), and signalling by pid.

use crate::error::{Error, Result, py_os_error};
use rustix::process::{Pid, Signal, kill_process, test_kill_process};
use spine_wire::pyjson::repr_strs;
use std::io::{self, Read};
use std::os::unix::process::ExitStatusExt;
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

/// A finished child: Python's `returncode` (negative signal number if killed) and its output.
#[derive(Clone, Debug)]
pub struct Finished {
    pub returncode: i32,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

/// Why a child could not be run to completion, worded as Python's exception `str()`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunError(pub String);

fn argv_repr(argv: &[String]) -> String {
    let refs: Vec<&str> = argv.iter().map(String::as_str).collect();
    repr_strs(&refs, false)
}

/// `subprocess.run(argv, timeout=...)`, capturing output or discarding it. On timeout the child
/// is killed and reaped.
pub fn run(
    argv: &[String],
    timeout: Duration,
    capture: bool,
) -> std::result::Result<Finished, RunError> {
    let Some((prog, args)) = argv.split_first() else {
        return Err(RunError("empty argv".to_string()));
    };
    let out = || {
        if capture {
            Stdio::piped()
        } else {
            Stdio::null()
        }
    };
    let mut child = Command::new(prog)
        .args(args)
        .stdin(Stdio::null())
        .stdout(out())
        .stderr(out())
        .spawn()
        .map_err(|e| {
            let (_, base) = py_os_error(&e);
            RunError(format!("{base}: {}", spine_wire::pyjson::repr_str(prog)))
        })?;
    let reader = |pipe: Option<Box<dyn Read + Send>>| {
        spawn_thread("spine-pipe", move || {
            let mut buf = Vec::new();
            if let Some(mut p) = pipe {
                let _ = p.read_to_end(&mut buf);
            }
            buf
        })
    };
    // If a reader can't start, the child must not outlive us unreaped.
    let abandon = |child: &mut std::process::Child, e: Error| {
        let _ = child.kill();
        let _ = child.wait();
        RunError(e.message().to_string())
    };
    let out_t = match reader(
        child
            .stdout
            .take()
            .map(|p| Box::new(p) as Box<dyn Read + Send>),
    ) {
        Ok(t) => t,
        Err(e) => return Err(abandon(&mut child, e)),
    };
    let err_t = match reader(
        child
            .stderr
            .take()
            .map(|p| Box::new(p) as Box<dyn Read + Send>),
    ) {
        Ok(t) => t,
        Err(e) => {
            let err = abandon(&mut child, e);
            let _ = out_t.join();
            return Err(err);
        }
    };
    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break s,
            Ok(None) => {}
            Err(e) => return Err(RunError(py_os_error(&e).1)),
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return Err(RunError(format!(
                "Command '{}' timed out after {} seconds",
                argv_repr(argv),
                timeout.as_secs()
            )));
        }
        thread::sleep(Duration::from_millis(10));
    };
    let returncode = match (status.code(), status.signal()) {
        (Some(c), _) => c,
        (None, Some(s)) => -s,
        (None, None) => -1,
    };
    let joined = |t: thread::JoinHandle<Vec<u8>>| {
        t.join()
            .map_err(|_| RunError("a pipe reader thread panicked".to_string()))
    };
    let stdout = joined(out_t)?;
    let stderr = joined(err_t)?;
    Ok(Finished {
        returncode,
        stdout,
        stderr,
    })
}

/// `subprocess.run(argv, check=True, timeout=..., stdout=DEVNULL, stderr=DEVNULL)`.
pub fn run_checked(argv: &[String], timeout: Duration) -> std::result::Result<(), RunError> {
    let f = run(argv, timeout, false)?;
    if f.returncode != 0 {
        return Err(RunError(format!(
            "Command '{}' returned non-zero exit status {}.",
            argv_repr(argv),
            f.returncode
        )));
    }
    Ok(())
}

/// Python's `int(value)` for a JSON value (a `server.json` pid).
pub fn py_int_of(v: Option<&serde_json::Value>) -> Result<i128> {
    use serde_json::Value;
    match v {
        Some(Value::Number(n)) => {
            if let Some(i) = n.as_i64() {
                Ok(i128::from(i))
            } else if let Some(u) = n.as_u64() {
                Ok(i128::from(u))
            } else {
                let f = n.as_f64().unwrap_or(f64::NAN);
                if f.is_nan() {
                    Err(Error::uncaught(
                        "ValueError",
                        "cannot convert float NaN to integer",
                    ))
                } else if f.is_infinite() {
                    Err(Error::uncaught(
                        "OverflowError",
                        "cannot convert float infinity to integer",
                    ))
                } else {
                    Ok(f.trunc() as i128)
                }
            }
        }
        Some(Value::Bool(b)) => Ok(i128::from(*b)),
        Some(Value::String(s)) => crate::py::py_int(s).ok_or_else(|| {
            Error::uncaught(
                "ValueError",
                format!(
                    "invalid literal for int() with base 10: {}",
                    spine_wire::pyjson::repr_str(s)
                ),
            )
        }),
        None => Ok(0),
        Some(other) => {
            let ty = match other {
                Value::Null => "NoneType",
                Value::Array(_) => "list",
                Value::Bool(_) | Value::Number(_) | Value::String(_) | Value::Object(_) => "dict",
            };
            Err(Error::uncaught(
                "TypeError",
                format!(
                    "int() argument must be a string, a bytes-like object or a real number, not '{ty}'"
                ),
            ))
        }
    }
}

/// A pid read from `server.json`. Only a positive pid names one process: `0` and negative values
/// would address process groups (`kill(0, ..)` is our own group, `kill(-1, ..)` every process we
/// may signal), so they mark a corrupt runtime file. Too large for `pid_t`: as Python's
/// `OverflowError`.
fn c_pid(pid: i128) -> Result<Pid> {
    if pid <= 0 {
        return Err(Error::uncaught(
            "ValueError",
            format!(
                "server.json pid {pid} is not a positive process id (corrupt runtime file; \
                 delete it if no server is running)"
            ),
        ));
    }
    let raw = i32::try_from(pid)
        .map_err(|_| Error::uncaught("OverflowError", "signed integer is greater than maximum"))?;
    Pid::from_raw(raw).ok_or_else(|| Error::invariant("a positive pid_t is a valid Pid"))
}

/// `os.kill(pid, 0)`: alive unless it does not exist (`EPERM` means alive, owned by someone else).
pub fn pid_alive(pid: i128) -> Result<bool> {
    let pid = c_pid(pid)?;
    match test_kill_process(pid) {
        Ok(()) => Ok(true),
        Err(e) if e == rustix::io::Errno::SRCH => Ok(false),
        Err(e) if e == rustix::io::Errno::PERM => Ok(true),
        Err(e) => Err(Error::io(&io::Error::from(e))),
    }
}

/// `os.kill(pid, SIGTERM)`.
pub fn terminate(pid: i128) -> Result<()> {
    let pid = c_pid(pid)?;
    kill_process(pid, Signal::TERM).map_err(|e| Error::io(&io::Error::from(e)))
}

/// Start a named thread; failure to start one (`EAGAIN`: thread or process limits) is a typed
/// error, as Python's `RuntimeError: can't start new thread`, never a panic.
pub fn spawn_thread<F, T>(name: &str, f: F) -> Result<thread::JoinHandle<T>>
where
    F: FnOnce() -> T + Send + 'static,
    T: Send + 'static,
{
    thread::Builder::new()
        .name(name.to_string())
        .spawn(f)
        .map_err(|e| {
            Error::uncaught(
                "RuntimeError",
                format!("can't start new thread ({})", py_os_error(&e).1),
            )
        })
}

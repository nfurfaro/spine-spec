//! Shell errors: a typed [`SpineError`] from the core or wire layer, or a failure the shell does
//! not classify (an OS error, undecodable bytes, a malformed runtime file), which exits
//! [`EXIT_INTERNAL`] (70) with the usual one-line JSON error on stderr.

use spine_core::SpineError;
use spine_wire::pyjson::repr_str;
use std::fmt;
use std::io;
use std::path::Path;

/// Exit codes are a contract for scripts and agents; `api list` prints them.
pub const EXIT_OK: i32 = 0;
/// Well-formed, but not allowed now (a rule, the phase, a running server), or an outside step failed.
pub const EXIT_REJECTED: i32 = 1;
/// Malformed command or arguments.
pub const EXIT_INVALID: i32 = 2;
/// The log fails replay: fix the log, don't work around it.
pub const EXIT_CORRUPT: i32 = 3;
/// `wait --timeout` elapsed with nothing to claim.
pub const EXIT_TIMEOUT: i32 = 4;
/// An internal error: a broken invariant (a bug in spine), or a failure the shell does not
/// classify (an OS error, an undecodable or malformed file).
pub const EXIT_INTERNAL: i32 = 70;

/// `(code, meaning)` in the order `api list` prints them.
pub const EXIT_CODES: [(i32, &str); 6] = [
    (EXIT_OK, "ok"),
    (EXIT_REJECTED, "rejected"),
    (EXIT_INVALID, "invalid"),
    (EXIT_CORRUPT, "corrupt log"),
    (EXIT_TIMEOUT, "timed out"),
    (EXIT_INTERNAL, "internal error"),
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error {
    /// A typed error from the core or the wire layer.
    Spine(SpineError),
    /// A failure the shell does not classify (exit 70): OS errors, undecodable files, a malformed
    /// `server.json` or `notes.json`. `exc` is the Python-style class name printed as `error`
    /// (`FileNotFoundError`, `ValueError`, ...), `msg` the message.
    Uncaught { exc: String, msg: String },
}

pub type Result<T> = std::result::Result<T, Error>;

impl Error {
    pub fn invalid(msg: impl Into<String>) -> Error {
        Error::Spine(SpineError::Invalid(msg.into()))
    }

    pub fn rejected(msg: impl Into<String>) -> Error {
        Error::Spine(SpineError::Rejected(msg.into()))
    }

    pub fn corrupt(msg: impl Into<String>) -> Error {
        Error::Spine(SpineError::Corrupt(msg.into()))
    }

    pub fn invariant(msg: impl Into<String>) -> Error {
        Error::Spine(SpineError::Invariant(msg.into()))
    }

    pub fn uncaught(exc: &str, msg: impl Into<String>) -> Error {
        Error::Uncaught {
            exc: exc.to_string(),
            msg: msg.into(),
        }
    }

    /// An I/O error on `path`, worded as Python's `OSError` (`[Errno 2] No such file or directory: 'p'`).
    pub fn io_at(e: &io::Error, path: &Path) -> Error {
        let (exc, base) = py_os_error(e);
        Error::Uncaught {
            exc,
            msg: format!("{base}: {}", repr_str(&path.to_string_lossy())),
        }
    }

    /// An I/O error with no path attached.
    pub fn io(e: &io::Error) -> Error {
        let (exc, msg) = py_os_error(e);
        Error::Uncaught { exc, msg }
    }

    /// The exception class name printed as `error` on stderr.
    pub fn kind_name(&self) -> &str {
        match self {
            Error::Spine(e) => e.kind_name(),
            Error::Uncaught { exc, .. } => exc,
        }
    }

    pub fn message(&self) -> &str {
        match self {
            Error::Spine(e) => e.message(),
            Error::Uncaught { msg, .. } => msg,
        }
    }

    /// The CLI exit status: the typed kinds' codes, and 70 for anything the shell does not
    /// classify.
    pub fn exit_code(&self) -> i32 {
        match self {
            Error::Spine(SpineError::Invariant(_)) | Error::Uncaught { .. } => EXIT_INTERNAL,
            Error::Spine(SpineError::Corrupt(_)) => EXIT_CORRUPT,
            Error::Spine(SpineError::Rejected(_)) => EXIT_REJECTED,
            Error::Spine(SpineError::Invalid(_)) => EXIT_INVALID,
        }
    }

    /// True for `SpineCorrupt`, which several reference code paths catch on their own.
    pub fn is_corrupt(&self) -> bool {
        matches!(self, Error::Spine(SpineError::Corrupt(_)))
    }
}

impl From<SpineError> for Error {
    fn from(e: SpineError) -> Error {
        Error::Spine(e)
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.message())
    }
}

impl std::error::Error for Error {}

/// Write a diagnostic line to stderr. Unlike `eprint!`, a failing stderr (closed pipe) does not
/// panic; there is nowhere left to report that failure, so it is dropped.
pub fn report(text: &str) {
    use std::io::Write;
    let mut err = io::stderr().lock();
    let _ = err.write_all(text.as_bytes()).and_then(|()| err.flush());
}

/// `(class name, "[Errno N] strerror")` for an I/O error, as Python's `OSError` words it.
pub fn py_os_error(e: &io::Error) -> (String, String) {
    let Some(code) = e.raw_os_error() else {
        let k = e.kind();
        let exc = if k == io::ErrorKind::TimedOut || k == io::ErrorKind::WouldBlock {
            "TimeoutError"
        } else if k == io::ErrorKind::BrokenPipe {
            "BrokenPipeError"
        } else if k == io::ErrorKind::ConnectionReset {
            "ConnectionResetError"
        } else if k == io::ErrorKind::InvalidData {
            "UnicodeDecodeError"
        } else {
            "OSError"
        };
        return (exc.to_string(), e.to_string());
    };
    let errno = rustix::io::Errno::from_raw_os_error(code);
    let exc = if errno == rustix::io::Errno::NOENT {
        "FileNotFoundError"
    } else if errno == rustix::io::Errno::EXIST {
        "FileExistsError"
    } else if errno == rustix::io::Errno::ACCESS || errno == rustix::io::Errno::PERM {
        "PermissionError"
    } else if errno == rustix::io::Errno::ISDIR {
        "IsADirectoryError"
    } else if errno == rustix::io::Errno::NOTDIR {
        "NotADirectoryError"
    } else if errno == rustix::io::Errno::PIPE {
        "BrokenPipeError"
    } else if errno == rustix::io::Errno::CONNRESET {
        "ConnectionResetError"
    } else if errno == rustix::io::Errno::SRCH {
        "ProcessLookupError"
    } else if errno == rustix::io::Errno::AGAIN || errno == rustix::io::Errno::TIMEDOUT {
        "TimeoutError"
    } else {
        "OSError"
    };
    let text = e.to_string();
    let suffix = format!(" (os error {code})");
    let strerror = text.strip_suffix(&suffix).unwrap_or(&text);
    (exc.to_string(), format!("[Errno {code}] {strerror}"))
}

/// Python's `UnicodeDecodeError` text for bytes that are not UTF-8.
pub fn utf8_error(bytes: &[u8], e: &std::str::Utf8Error) -> Error {
    let pos = e.valid_up_to();
    let byte = bytes.get(pos).copied().unwrap_or(0);
    let reason = match e.error_len() {
        None => "unexpected end of data",
        Some(_) if byte >= 0xf8 || (0x80..0xc2).contains(&byte) => "invalid start byte",
        Some(_) => "invalid continuation byte",
    };
    Error::uncaught(
        "UnicodeDecodeError",
        format!("'utf-8' codec can't decode byte 0x{byte:02x} in position {pos}: {reason}"),
    )
}

/// Bytes -> `String`, failing as Python's strict UTF-8 decode does.
pub fn decode_utf8(bytes: Vec<u8>) -> Result<String> {
    match String::from_utf8(bytes) {
        Ok(s) => Ok(s),
        Err(e) => Err(utf8_error(e.as_bytes(), &e.utf8_error())),
    }
}

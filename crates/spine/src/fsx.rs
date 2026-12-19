//! File primitives: private atomic writes, the inter-process lock, and the append-only log.

use crate::error::{Error, Result, decode_utf8};
use crate::paths::Paths;
use crate::py::universal_newlines;
use rustix::fs::{FlockOperation, Mode, OFlags, flock};
use spine_core::pyunicode::strip;
use std::fs::{self, File};
use std::io::{self, Write};
use std::os::fd::OwnedFd;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

fn open_nofollow_raw(path: &Path, flags: OFlags, mode: u32) -> rustix::io::Result<File> {
    let fd: OwnedFd = rustix::fs::open(
        path,
        flags | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::from_raw_mode(mode as _),
    )?;
    Ok(File::from(fd))
}

fn open_nofollow(path: &Path, flags: OFlags, mode: u32) -> Result<File> {
    open_nofollow_raw(path, flags, mode).map_err(|e| Error::io_at(&io::Error::from(e), path))
}

/// Create (or truncate) `path` and write `data`, refusing to follow a symlink there.
pub fn write_nofollow(path: &Path, data: &[u8], mode: u32) -> Result<()> {
    let mut f = open_nofollow(path, OFlags::WRONLY | OFlags::CREATE | OFlags::TRUNC, mode)?;
    f.write_all(data).map_err(|e| Error::io_at(&e, path))
}

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// Atomic 0600 write that refuses to follow a symlink at the temp path.
pub fn write_private(path: &Path, data: &[u8]) -> Result<()> {
    write_atomic(path, data, 0o600)
}

/// Atomic write: a fresh temp file beside `path` (unique name, `O_CREAT|O_EXCL|O_NOFOLLOW`, so a
/// planted file or symlink is never written through), fsynced, renamed over `path` (which
/// replaces a symlink there rather than following it), then the directory fsynced. `mode` is
/// filtered by the umask as usual.
pub fn write_atomic(path: &Path, data: &[u8], mode: u32) -> Result<()> {
    let name = path
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let tmp = path.with_file_name(format!(
        ".{name}.{}.{}.tmp",
        std::process::id(),
        TMP_SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    let mut f = open_nofollow(&tmp, OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL, mode)?;
    let written = f
        .write_all(data)
        .map_err(|e| Error::io_at(&e, &tmp))
        .and_then(|()| fsync(&f, &tmp));
    drop(f);
    let renamed = written.and_then(|()| fs::rename(&tmp, path).map_err(|e| Error::io_at(&e, &tmp)));
    if let Err(e) = renamed {
        // Our own temp file (created exclusively above): don't leave it behind.
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }
    fsync_parent(path)
}

/// fsync the directory holding `path`, so a create or rename in it is durable.
fn fsync_parent(path: &Path) -> Result<()> {
    let dir = match path.parent() {
        Some(d) if !d.as_os_str().is_empty() => d,
        Some(_) | None => Path::new("."),
    };
    let fd = rustix::fs::open(
        dir,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .map_err(|e| Error::io_at(&io::Error::from(e), dir))?;
    rustix::fs::fsync(&fd).map_err(|e| Error::io_at(&io::Error::from(e), dir))
}

/// An exclusive `flock` on the spec's lock file, released on drop.
#[derive(Debug)]
pub struct FileLock {
    fd: File,
}

impl FileLock {
    /// Ensure the runtime directory exists, then block until the lock is ours.
    pub fn acquire(paths: &Paths) -> Result<FileLock> {
        paths.ensure_runtime()?;
        let fd = open_nofollow(&paths.lock, OFlags::CREATE | OFlags::RDWR, 0o600)?;
        flock(&fd, FlockOperation::LockExclusive)
            .map_err(|e| Error::io_at(&io::Error::from(e), &paths.lock))?;
        Ok(FileLock { fd })
    }
}

impl Drop for FileLock {
    fn drop(&mut self) {
        // Closing the descriptor releases the lock as well; unlocking first mirrors the reference.
        let _ = flock(&self.fd, FlockOperation::Unlock);
    }
}

/// The file's bytes, or `None` if it does not exist (`Path.exists()` then `read_bytes()`).
pub fn read_if_exists(path: &Path) -> Result<Option<Vec<u8>>> {
    match fs::read(path) {
        Ok(b) => Ok(Some(b)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(Error::io_at(&e, path)),
    }
}

/// `Path.read_text(encoding="utf-8")`: strict UTF-8 with universal newlines.
pub fn read_text(path: &Path) -> Result<String> {
    let bytes = fs::read(path).map_err(|e| Error::io_at(&e, path))?;
    Ok(universal_newlines(decode_utf8(bytes)?))
}

/// The log's lines. A missing or empty log has none; a partial last line or a blank line is
/// corruption (never repaired silently).
pub fn read_log_lines(log: &Path) -> Result<Vec<String>> {
    let Some(data) = read_if_exists(log)? else {
        return Ok(Vec::new());
    };
    if data.is_empty() {
        return Ok(Vec::new());
    }
    if data.last() != Some(&b'\n') {
        return Err(Error::corrupt(format!(
            "{} ends with a partial line (interrupted write?). Fix or truncate it by hand.",
            log.display()
        )));
    }
    // Not UTF-8 is corruption like a partial or blank line, located the same way (exit 3, not 70).
    let text = match String::from_utf8(data) {
        Ok(t) => t,
        Err(e) => {
            let bytes = e.as_bytes();
            let pos = e.utf8_error().valid_up_to();
            let line_start = bytes[..pos]
                .iter()
                .rposition(|&b| b == b'\n')
                .map_or(0, |i| i + 1);
            let line = bytes[..pos].iter().filter(|&&b| b == b'\n').count() + 1;
            return Err(Error::corrupt(format!(
                "{} line {line} is not valid UTF-8 (byte 0x{:02x} at column {}). Fix or truncate it by hand.",
                log.display(),
                bytes[pos],
                pos - line_start + 1
            )));
        }
    };
    let mut lines: Vec<String> = text.split('\n').map(str::to_string).collect();
    lines.pop();
    for (n, line) in lines.iter().enumerate() {
        if strip(line).is_empty() {
            return Err(Error::corrupt(format!(
                "{} line {} is blank",
                log.display(),
                n + 1
            )));
        }
    }
    Ok(lines)
}

/// Append one line and fsync it (and the directory, when this created the log). The caller holds
/// the [`FileLock`].
pub fn append_log_line(log: &Path, line: &str) -> Result<()> {
    if let Some(parent) = log.parent() {
        fs::create_dir_all(parent).map_err(|e| Error::io_at(&e, parent))?;
    }
    let append = OFlags::WRONLY | OFlags::APPEND;
    let (mut f, created) =
        match open_nofollow_raw(log, append | OFlags::CREATE | OFlags::EXCL, 0o644) {
            Ok(f) => (f, true),
            Err(e) if e == rustix::io::Errno::EXIST => (open_nofollow(log, append, 0)?, false),
            Err(e) => return Err(Error::io_at(&io::Error::from(e), log)),
        };
    let mut buf = String::with_capacity(line.len() + 1);
    buf.push_str(line);
    buf.push('\n');
    f.write_all(buf.as_bytes())
        .map_err(|e| Error::io_at(&e, log))?;
    fsync(&f, log)?;
    if created {
        fsync_parent(log)?;
    }
    Ok(())
}

/// `os.fsync` (plain `fsync(2)`, as the reference; not macOS's stronger `F_FULLFSYNC`).
fn fsync(f: &File, path: &Path) -> Result<()> {
    rustix::fs::fsync(f).map_err(|e| Error::io_at(&io::Error::from(e), path))
}

fn key_of(m: &fs::Metadata) -> (u64, u64, i128) {
    use std::os::unix::fs::MetadataExt;
    (
        m.ino(),
        m.size(),
        i128::from(m.mtime()) * 1_000_000_000 + i128::from(m.mtime_nsec()),
    )
}

/// `(inode, size, mtime_ns)`, or `None` if the file is missing: the cache and change key.
pub fn file_key(path: &Path) -> Result<Option<(u64, u64, i128)>> {
    match fs::metadata(path) {
        Ok(m) => Ok(Some(key_of(&m))),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(Error::io_at(&e, path)),
    }
}

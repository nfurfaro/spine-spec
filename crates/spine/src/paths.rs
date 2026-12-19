//! Where a spec lives: the log, the rendered ledger and the private runtime directory.

use crate::error::{Error, Result};
use crate::py::{is_spec_name, shlex_quote};
use rustix::fs::{AtFlags, FileType, Mode, OFlags};
use rustix::io::Errno;
use rustix::process::geteuid;
use std::fs;
use std::io::{self, Write};
use std::os::fd::OwnedFd;
use std::path::{Component, Path, PathBuf};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Paths {
    pub root: PathBuf,
    pub name: Option<String>,
    pub spec_dir: PathBuf,
    pub log: PathBuf,
    pub ledger: PathBuf,
    pub spine_dir: PathBuf,
    pub runtime: PathBuf,
    pub lock: PathBuf,
    pub server_json: PathBuf,
    pub notes: PathBuf,
    pub waiters: PathBuf,
    /// The Unix socket `spine link` asks a running server for a one-time link on.
    pub link_sock: PathBuf,
}

/// The link socket's name in the runtime directory.
pub const LINK_SOCK: &str = "link.sock";

impl Paths {
    /// `name` selects a spec in a repo with several; `None` is the default spec.
    pub fn new(root: &Path, name: Option<&str>) -> Result<Paths> {
        if let Some(n) = name {
            if !is_spec_name(n) || n == "ledger" || n == "default" {
                return Err(Error::invalid(
                    "--name must be 1-40 chars of [a-z0-9_-], not 'ledger' or 'default' (omit it for the default spec)",
                ));
            }
        }
        let root = resolve(root)?;
        let spec_dir = root.join("docs").join("spec");
        let (log, ledger) = match name {
            Some(n) => (format!("{n}.events.jsonl"), format!("{n}_ledger.md")),
            None => ("ledger.events.jsonl".to_string(), "ledger.md".to_string()),
        };
        let spine_dir = root.join(".spine");
        let runtime = spine_dir.join(name.unwrap_or("default"));
        Ok(Paths {
            name: name.map(str::to_string),
            log: spec_dir.join(log),
            ledger: spec_dir.join(ledger),
            lock: runtime.join("lock"),
            server_json: runtime.join("server.json"),
            notes: runtime.join("notes.json"),
            waiters: runtime.join("waiters"),
            link_sock: runtime.join(LINK_SOCK),
            runtime,
            spine_dir,
            spec_dir,
            root,
        })
    }

    /// `--root ... [--name ...]` for commands we print or send in nudges.
    pub fn cli_args(&self) -> String {
        let mut out = format!("--root {}", shlex_quote(&self.root.to_string_lossy()));
        if let Some(n) = &self.name {
            out.push_str(&format!(" --name {n}"));
        }
        out
    }

    /// `spine <sub>` for this spec, as hints to a person or agent spell it: with `--name` for a
    /// named spec, so following the hint reaches this spec and not the default one. No `--root`:
    /// hints are read in the repo, where the default root is right, and a path would only clutter
    /// them.
    pub fn command(&self, sub: &str) -> String {
        match &self.name {
            Some(n) => format!("spine {sub} --name {n}"),
            None => format!("spine {sub}"),
        }
    }

    /// The log's file name (`ledger.events.jsonl`), as the rendered ledger cites it.
    pub fn log_name(&self) -> String {
        file_name(&self.log)
    }

    /// The ledger's file name (`ledger.md`).
    pub fn ledger_name(&self) -> String {
        file_name(&self.ledger)
    }

    /// Create `.spine/` (0700, gitignored), the runtime directory (0700) and `waiters/`.
    ///
    /// Each is opened relative to its (already checked) parent with `O_NOFOLLOW`, must be a real
    /// directory owned by this user, and is chmodded through its descriptor, so nothing is
    /// created, chmodded or written through a symlink someone planted. `.gitignore` is created
    /// exclusively and, if present, must be a regular file of ours. Returns the runtime
    /// directory, opened that way.
    pub fn ensure_runtime(&self) -> Result<OwnedFd> {
        let root = rustix::fs::open(
            &self.root,
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
            Mode::empty(),
        )
        // Named as `.spine`, as `mkdir` there would have failed.
        .map_err(|e| Error::io_at(&io::Error::from(e), &self.spine_dir))?;
        let spine = private_subdir(&root, ".spine", &self.spine_dir, true)?;
        ensure_gitignore(&spine, &self.spine_dir.join(".gitignore"))?;
        let runtime = private_subdir(
            &spine,
            self.name.as_deref().unwrap_or("default"),
            &self.runtime,
            true,
        )?;
        private_subdir(&runtime, "waiters", &self.waiters, false)?;
        Ok(runtime)
    }
}

fn refuse(shown: &Path, what: &str) -> Error {
    Error::rejected(format!(
        "{} {what}; refusing to use it (remove it and retry)",
        shown.display()
    ))
}

/// `mkdirat(parent, name, 0700)` if missing, then open it without following a symlink and check
/// it is a directory owned by us; optionally `fchmod` it to 0700.
fn private_subdir(parent: &OwnedFd, name: &str, shown: &Path, chmod: bool) -> Result<OwnedFd> {
    match rustix::fs::mkdirat(parent, name, Mode::from_raw_mode(0o700)) {
        Ok(()) => {}
        Err(e) if e == Errno::EXIST => {}
        Err(e) => return Err(Error::io_at(&io::Error::from(e), shown)),
    }
    let fd = rustix::fs::openat(
        parent,
        name,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .map_err(|e| {
        if e == Errno::LOOP || e == Errno::NOTDIR {
            refuse(shown, "is a symlink or not a directory")
        } else {
            Error::io_at(&io::Error::from(e), shown)
        }
    })?;
    let st = rustix::fs::fstat(&fd).map_err(|e| Error::io_at(&io::Error::from(e), shown))?;
    if st.st_uid != geteuid().as_raw() {
        return Err(refuse(shown, "is not owned by you"));
    }
    if chmod {
        rustix::fs::fchmod(&fd, Mode::from_raw_mode(0o700))
            .map_err(|e| Error::io_at(&io::Error::from(e), shown))?;
    }
    Ok(fd)
}

/// `.spine/.gitignore` = `*`: created exclusively, never through a symlink; an existing one must
/// be a regular file owned by us (its content is left alone, as before).
fn ensure_gitignore(spine: &OwnedFd, shown: &Path) -> Result<()> {
    let created = rustix::fs::openat(
        spine,
        ".gitignore",
        OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::from_raw_mode(0o666),
    );
    match created {
        Ok(fd) => {
            let mut f = fs::File::from(fd);
            f.write_all(b"*\n").map_err(|e| Error::io_at(&e, shown))
        }
        Err(e) if e == Errno::EXIST => {
            let st = rustix::fs::statat(spine, ".gitignore", AtFlags::SYMLINK_NOFOLLOW)
                .map_err(|e| Error::io_at(&io::Error::from(e), shown))?;
            if FileType::from_raw_mode(st.st_mode) != FileType::RegularFile {
                return Err(refuse(shown, "is a symlink or not a regular file"));
            }
            if st.st_uid != geteuid().as_raw() {
                return Err(refuse(shown, "is not owned by you"));
            }
            Ok(())
        }
        Err(e) => Err(Error::io_at(&io::Error::from(e), shown)),
    }
}

fn file_name(p: &Path) -> String {
    p.file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// `Path.exists()`: follows symlinks; any error counts as "no".
pub fn exists(p: &Path) -> bool {
    fs::metadata(p).is_ok()
}

/// `Path.resolve()` (non-strict): absolute, symlinks resolved where the path exists, `..` and `.`
/// folded, and a missing tail kept as written.
pub fn resolve(p: &Path) -> Result<PathBuf> {
    let abs = if p.is_absolute() {
        p.to_path_buf()
    } else {
        std::env::current_dir().map_err(|e| Error::io(&e))?.join(p)
    };
    let mut out = PathBuf::from("/");
    let mut resolving = true;
    for comp in abs.components() {
        match comp {
            Component::RootDir | Component::Prefix(_) | Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            Component::Normal(seg) => {
                out.push(seg);
                if resolving {
                    match fs::canonicalize(&out) {
                        Ok(real) => out = real,
                        Err(_) => {
                            if fs::symlink_metadata(&out).is_err() {
                                // Everything below a missing component is kept lexically.
                                resolving = false;
                            }
                        }
                    }
                }
            }
        }
    }
    Ok(out)
}

/// The nearest directory at or above `start` holding `.git` or `.jj`, else `start` itself.
pub fn find_root(start: &Path) -> Result<PathBuf> {
    let start = resolve(start)?;
    let mut cur = start.clone();
    loop {
        if exists(&cur.join(".git")) || exists(&cur.join(".jj")) {
            return Ok(cur);
        }
        if !cur.pop() {
            return Ok(start);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layout() {
        let p = Paths::new(Path::new("/r"), Some("billing")).unwrap();
        assert_eq!(p.log, PathBuf::from("/r/docs/spec/billing.events.jsonl"));
        assert_eq!(p.ledger, PathBuf::from("/r/docs/spec/billing_ledger.md"));
        assert_eq!(p.runtime, PathBuf::from("/r/.spine/billing"));
        assert_eq!(p.cli_args(), "--root /r --name billing");
        assert_eq!(p.command("link"), "spine link --name billing");
        let d = Paths::new(Path::new("/r"), None).unwrap();
        assert_eq!(d.log_name(), "ledger.events.jsonl");
        assert_eq!(d.ledger_name(), "ledger.md");
        assert_eq!(d.command("link"), "spine link");
        assert_eq!(d.runtime, PathBuf::from("/r/.spine/default"));
        for bad in ["../x", "Billing", "ledger", "default", &"a".repeat(41), ""] {
            assert!(Paths::new(Path::new("/r"), Some(bad)).is_err(), "{bad}");
        }
    }

    #[test]
    fn resolve_folds_missing_tails() {
        assert_eq!(
            resolve(Path::new("/nonexistent-spine/a/../b/./c")).unwrap(),
            PathBuf::from("/nonexistent-spine/b/c")
        );
    }
}

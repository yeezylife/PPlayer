//! Regular-file-only filesystem primitives (local deviation:
//! non-regular-file closure).
//!
//! State and cache files all over the workspace — config, the
//! Trakt token and its legacy-token gate, the unknown-baseline
//! marker, sync history, settlement intents, the local-browser
//! session, active sessions, the device id, the log files, the
//! selector API/image caches, the Bangumi subject/backfill
//! caches, download task JSON and data files, window/server
//! state, update downloads — are read or written at startup or
//! while holding locks (the GUI config lock, the token-file
//! lock, the intent-file lock, the history-store lock, the log
//! mutex, the selector cache lock). A bare
//! `File::open` / `fs::read` on a FIFO at one of those paths
//! blocks until a writer appears, wedging startup or every
//! operation behind the lock, and
//! a device file can stream without bound. A metadata pre-check
//! alone cannot close this: the path can be swapped for a FIFO
//! between the check and the open. So on Unix the open itself is
//! non-blocking (a no-op for regular files) and the opened
//! handle is then `fstat`-checked; a non-regular file is
//! rejected with `InvalidData` without ever being read or
//! written, whatever shape the path had at any earlier check.
//! Symlinks to regular files open normally. Behavior for regular
//! files is identical to the bare std calls, including the
//! `NotFound` error kind callers match on.
//!
//! The primitive lives in `etlp-core` (not `etlp-config`, where
//! it started) so every crate that owns one of those state files
//! can route through it without a dependency cycle. The
//! `no_bare_file_io_outside_regular_file_primitives` test below
//! scans the workspace and fails on any new bare
//! `fs::read`/`write`/`copy` or `File::open`/`create` outside
//! this module, so the closure cannot silently regress one
//! sibling site at a time.

use std::io::{Read as _, Write as _};
use std::path::Path;

/// Open `path` with caller-supplied `options` only if it is a
/// regular file; see the module docs. This is the escape hatch
/// for shapes the named helpers do not cover (`create_new`
/// temps, lock files, truncate-in-place): the caller's std
/// options (mode, `create_new`, append, …) are preserved, and
/// the opened handle is still `fstat`-checked before use, so a
/// FIFO or device at `path` fails fast instead of blocking or
/// streaming. The non-blocking flag stays on the returned
/// handle, which is a no-op for regular files.
///
/// Unix caveat: the primitive must own `custom_flags` to add
/// `O_NONBLOCK`, and `OpenOptions` exposes no getter, so any
/// `custom_flags` the caller set are overwritten, not merged.
/// Callers needing extra Unix flags (`O_NOFOLLOW`, …) pass
/// them to [`open_regular_file_with_options_and_extra_flags`]
/// instead of setting them on `options`.
pub fn open_regular_file_with_options(
    path: &Path,
    options: &mut std::fs::OpenOptions,
) -> std::io::Result<std::fs::File> {
    open_regular_file_with_options_and_extra_flags(path, options, 0)
}

/// [`open_regular_file_with_options`] plus extra Unix
/// `custom_flags` (e.g. `libc::O_NOFOLLOW`), OR-ed with the
/// primitive's own `O_NONBLOCK`. `extra_flags` is ignored on
/// non-Unix platforms.
pub fn open_regular_file_with_options_and_extra_flags(
    path: &Path,
    options: &mut std::fs::OpenOptions,
    extra_flags: i32,
) -> std::io::Result<std::fs::File> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.custom_flags(libc::O_NONBLOCK | extra_flags);
    }
    #[cfg(not(unix))]
    let _ = extra_flags;
    let file = options.open(path).map_err(|e| {
        // A no-reader FIFO write/append open fails with ENXIO
        // before the fstat check can run. Normalize it to the
        // same InvalidData every other non-regular shape
        // returns, so callers can classify "not a regular
        // file" by kind alone (e.g. the downloader treats it
        // as non-retryable instead of re-requesting forever).
        #[cfg(unix)]
        if e.raw_os_error() == Some(libc::ENXIO) {
            return std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!("{} exists but is not a regular file", path.display()),
            );
        }
        e
    })?;
    if !file.metadata()?.is_file() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("{} exists but is not a regular file", path.display()),
        ));
    }
    Ok(file)
}

/// Open `path` for reading only if it is a regular file.
pub fn open_regular_file(path: &Path) -> std::io::Result<std::fs::File> {
    open_regular_file_with_options(path, std::fs::OpenOptions::new().read(true))
}

/// Open `path` for appending, creating it if missing, only if
/// it is a regular file. An existing FIFO fails fast at the
/// non-blocking write open (`ENXIO`, no reader) instead of
/// blocking until a reader appears; a device file is rejected
/// by the `fstat` check before anything is written.
pub fn open_regular_file_append(path: &Path) -> std::io::Result<std::fs::File> {
    open_regular_file_with_options(
        path,
        std::fs::OpenOptions::new().create(true).append(true),
    )
}

/// Read the whole of `path` as bytes, rejecting non-regular
/// files (see [`open_regular_file`]) instead of blocking on
/// them.
pub fn read_regular_file(path: &Path) -> std::io::Result<Vec<u8>> {
    let mut file = open_regular_file(path)?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    Ok(bytes)
}

/// Read the whole of `path` as UTF-8 text, rejecting
/// non-regular files (see [`open_regular_file`]) instead of
/// blocking on them. Invalid UTF-8 is an `InvalidData` error,
/// as with `std::fs::read_to_string`.
pub fn read_regular_file_to_string(path: &Path) -> std::io::Result<String> {
    let mut file = open_regular_file(path)?;
    let mut text = String::new();
    file.read_to_string(&mut text)?;
    Ok(text)
}

/// Write `contents` to `path`, creating or truncating it, only
/// if it is a regular file: the `std::fs::write` counterpart of
/// [`read_regular_file`]. An existing FIFO fails fast at the
/// non-blocking write open (`ENXIO`, no reader) instead of
/// blocking until a reader appears; a device file is rejected
/// by the `fstat` check before anything is written (the
/// truncate flag is a no-op on devices).
pub fn write_regular_file(path: &Path, contents: &[u8]) -> std::io::Result<()> {
    let mut file = open_regular_file_with_options(
        path,
        std::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true),
    )?;
    file.write_all(contents)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Run `f` on a thread and fail (rather than hang the suite)
    /// if it does not finish promptly: a regression to a bare
    /// blocking open of a FIFO must surface as a test failure,
    /// not a stuck CI job.
    #[cfg(unix)]
    fn without_hanging<T: Send + 'static>(
        f: impl FnOnce() -> T + Send + 'static,
    ) -> T {
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(f());
        });
        rx.recv_timeout(std::time::Duration::from_secs(5))
            .expect("operation blocked (FIFO open regression?)")
    }

    #[cfg(unix)]
    fn make_fifo(path: &Path) {
        let status = std::process::Command::new("mkfifo")
            .arg(path)
            .status()
            .expect("run mkfifo");
        assert!(status.success(), "mkfifo {}", path.display());
    }

    #[test]
    fn regular_file_read_and_append_roundtrip() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("state.json");
        // Missing file: `NotFound`, exactly like the bare read,
        // so callers' absent-file handling is unchanged.
        assert_eq!(
            read_regular_file(&path).expect_err("missing").kind(),
            std::io::ErrorKind::NotFound
        );
        assert_eq!(
            read_regular_file_to_string(&path)
                .expect_err("missing")
                .kind(),
            std::io::ErrorKind::NotFound
        );
        // Append creates, then appends.
        let mut file = open_regular_file_append(&path).expect("create");
        file.write_all(b"one\n").expect("write");
        drop(file);
        let mut file = open_regular_file_append(&path).expect("append");
        file.write_all(b"two\n").expect("write");
        drop(file);
        assert_eq!(read_regular_file(&path).expect("read"), b"one\ntwo\n");
        assert_eq!(
            read_regular_file_to_string(&path).expect("read string"),
            "one\ntwo\n"
        );
        // Write truncates like `std::fs::write`, and creates a
        // missing file.
        write_regular_file(&path, b"three").expect("overwrite");
        assert_eq!(read_regular_file(&path).expect("read"), b"three");
        let created = dir.path().join("created.json");
        write_regular_file(&created, b"{}").expect("create");
        assert_eq!(read_regular_file(&created).expect("read"), b"{}");
        // A directory is rejected, never read or written.
        assert!(open_regular_file(dir.path()).is_err());
        assert!(open_regular_file_append(dir.path()).is_err());
        assert!(write_regular_file(dir.path(), b"x").is_err());
    }

    #[cfg(unix)]
    #[test]
    fn fifo_is_rejected_without_blocking_on_every_entry_point() {
        let dir = tempfile::tempdir().expect("tempdir");
        let fifo = dir.path().join("state.json");
        make_fifo(&fifo);
        let link = dir.path().join("linked.json");
        std::os::unix::fs::symlink(&fifo, &link).expect("symlink to FIFO");
        for path in [fifo, link] {
            let p = path.clone();
            let err = without_hanging(move || read_regular_file(&p))
                .expect_err("FIFO read must error");
            assert_eq!(err.kind(), std::io::ErrorKind::InvalidData);
            let p = path.clone();
            let err = without_hanging(move || read_regular_file_to_string(&p))
                .expect_err("FIFO read_to_string must error");
            assert_eq!(err.kind(), std::io::ErrorKind::InvalidData);
            let p = path.clone();
            let err = without_hanging(move || open_regular_file(&p))
                .expect_err("FIFO open must error");
            assert_eq!(err.kind(), std::io::ErrorKind::InvalidData);
            // Append must fail fast too (no reader), never block
            // and never write into the pipe.
            let p = path.clone();
            let err = without_hanging(move || open_regular_file_append(&p))
                .expect_err("FIFO append must error");
            assert_eq!(
                err.kind(),
                std::io::ErrorKind::InvalidData,
                "ENXIO from a no-reader FIFO is normalized"
            );
            // Same for a truncating write.
            let p = path.clone();
            let err = without_hanging(move || write_regular_file(&p, b"{}"))
                .expect_err("FIFO write must error");
            assert_eq!(err.kind(), std::io::ErrorKind::InvalidData);
        }
        // A symlink to a regular file still opens normally
        // (dotfiles setups), for reading and appending alike.
        let target = dir.path().join("real.json");
        std::fs::write(&target, b"{}").expect("write target");
        let link = dir.path().join("alias.json");
        std::os::unix::fs::symlink(&target, &link).expect("symlink to file");
        assert_eq!(read_regular_file(&link).expect("read link"), b"{}");
        let mut file = open_regular_file_append(&link).expect("append link");
        file.write_all(b"\n").expect("write through link");
        drop(file);
        assert_eq!(
            std::fs::read(&target).expect("read target"),
            b"{}\n",
            "append through a symlink lands in the target"
        );
        write_regular_file(&link, b"[]").expect("write link");
        assert_eq!(
            std::fs::read(&target).expect("read target"),
            b"[]",
            "write through a symlink lands in the target"
        );
    }

    #[cfg(unix)]
    #[test]
    fn extra_flags_are_or_ed_with_nonblock() {
        // O_NOFOLLOW via extra_flags must reject a symlink
        // (ELOOP) while the plain primitive follows it: the
        // caller's Unix flags survive alongside O_NONBLOCK
        // instead of being overwritten by it.
        let dir = tempfile::tempdir().expect("tempdir");
        let target = dir.path().join("real.json");
        std::fs::write(&target, b"{}").expect("write target");
        let link = dir.path().join("alias.json");
        std::os::unix::fs::symlink(&target, &link).expect("symlink");
        assert!(open_regular_file(&link).is_ok());
        let err = open_regular_file_with_options_and_extra_flags(
            &link,
            std::fs::OpenOptions::new().read(true),
            libc::O_NOFOLLOW,
        )
        .expect_err("O_NOFOLLOW must reject the symlink");
        assert_eq!(err.raw_os_error(), Some(libc::ELOOP));
    }

    #[cfg(unix)]
    #[test]
    fn device_file_is_rejected_without_being_read_or_written() {
        // `/dev/zero` would stream without bound on a bare read;
        // `/dev/null` would silently swallow an append. Both
        // must be `InvalidData` before any byte moves.
        for path in [Path::new("/dev/zero"), Path::new("/dev/null")] {
            let p = path.to_path_buf();
            let err = without_hanging(move || read_regular_file(&p))
                .expect_err("device read must error");
            assert_eq!(err.kind(), std::io::ErrorKind::InvalidData);
            let err = open_regular_file_append(path)
                .expect_err("device append must error");
            assert_eq!(err.kind(), std::io::ErrorKind::InvalidData);
            let err = write_regular_file(path, b"x")
                .expect_err("device write must error");
            assert_eq!(err.kind(), std::io::ErrorKind::InvalidData);
        }
    }
    /// Anti-recurrence guard for the non-regular-file closure
    /// (local deviation): production code outside this module
    /// must not open/read/write/copy files through the bare
    /// std calls, because a FIFO or device at a state-file
    /// path blocks or streams without bound — often while
    /// holding a lock. Route through the primitives above
    /// (`open_regular_file_with_options` preserves caller
    /// flags such as `create_new`/mode for shapes the named
    /// helpers do not cover). This family was re-found by
    /// review round after round, one sibling site at a time;
    /// this scan closes the enumeration: a new bare site
    /// fails here until it is converted or allowlisted with
    /// a reason.
    ///
    /// Scope: `crates/` + `etlp-gui/src-tauri/src`, production
    /// code only (a top-level `#[cfg(test)] mod …` ends the
    /// scanned region; `tests/` dirs are skipped). Building
    /// an `OpenOptions` is fine — only opening through it
    /// bare is flagged, in every shape: `options.open(`,
    /// chained `OpenOptions::new()….open(`, a line-broken
    /// `.open(`, tokio options, any receiver name. The
    /// `.open(` pattern is deliberately receiver-agnostic;
    /// the one intentional non-file `.open(` (the mpv named
    /// pipe) is allowlisted below.
    #[test]
    fn no_bare_file_io_outside_regular_file_primitives() {
        // (relative path, exact trimmed line, reason)
        const ALLOWLIST: &[(&str, &str, &str)] = &[
            (
                "crates/etlp-sync/src/trakt.rs",
                "&& let Ok(dir) = std::fs::File::open(parent)",
                "fsync of the token file's parent directory; \
                     opening a directory never blocks",
            ),
            (
                "crates/etlp-player/src/transport.rs",
                ".open(pipe_path.as_ref())?;",
                "mpv Windows named-pipe client; not a file open",
            ),
        ];
        const PATTERNS: &[&str] = &[
            "fs::read(",
            "fs::read_to_string(",
            "fs::write(",
            "fs::copy(",
            "File::open(",
            "File::create(",
            "File::create_new(",
            // Receiver-agnostic: catches `options.open(`,
            // chained `OpenOptions::new()….open(`, tokio
            // options, and line-broken `.open(` alike. The
            // v24 shapes this closure converted were mostly
            // chained, so a literal `options.open(` pattern
            // would let them regress silently.
            ".open(",
            ".open (",
            "tokio::fs::File::open(",
            "tokio::fs::File::create(",
            "tokio::fs::read(",
            "tokio::fs::read_to_string(",
            "tokio::fs::write(",
        ];
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .canonicalize()
            .expect("workspace root");
        if !root.join("crates").is_dir() {
            // Packaged crate without the workspace around it:
            // nothing to scan.
            return;
        }
        let mut violations: Vec<String> = Vec::new();
        let mut allowed_seen: Vec<usize> = vec![0; ALLOWLIST.len()];
        for base in ["crates", "etlp-gui/src-tauri/src"] {
            let mut stack = vec![root.join(base)];
            while let Some(dir) = stack.pop() {
                let Ok(entries) = std::fs::read_dir(&dir) else {
                    continue;
                };
                for entry in entries.flatten() {
                    let path = entry.path();
                    if path.is_dir() {
                        if path
                            .file_name()
                            .is_some_and(|n| n == "tests" || n == "target")
                        {
                            continue;
                        }
                        stack.push(path);
                        continue;
                    }
                    if path.extension().is_none_or(|e| e != "rs") {
                        continue;
                    }
                    let rel = path
                        .strip_prefix(&root)
                        .expect("under root")
                        .to_string_lossy()
                        .replace('\\', "/");
                    if rel == "crates/etlp-core/src/fs.rs" {
                        continue;
                    }
                    let Ok(text) = std::fs::read_to_string(&path) else {
                        continue;
                    };
                    let lines: Vec<&str> = text.lines().collect();
                    // Production region ends at a top-level
                    // `#[cfg(test)]` introducing a module.
                    let mut cut = lines.len();
                    for (i, line) in lines.iter().enumerate() {
                        if *line == "#[cfg(test)]" {
                            let next = lines
                                .get(i + 1..i + 4)
                                .unwrap_or(&[])
                                .iter()
                                .find(|l| !l.trim().is_empty());
                            if next.is_some_and(|l| {
                                l.starts_with("mod ")
                                    || l.starts_with("pub mod ")
                            }) {
                                cut = i;
                                break;
                            }
                        }
                    }
                    for (i, line) in lines.iter().take(cut).enumerate() {
                        let trimmed = line.trim();
                        if trimmed.starts_with("//") {
                            continue;
                        }
                        let hit = PATTERNS.iter().any(|pat| {
                            line.match_indices(pat).any(|(at, _)| {
                                // Word boundary before the
                                // pattern, so e.g.
                                // `RotatingFile::open(` and
                                // `read_regular_file(`-style
                                // names do not match. Dot
                                // patterns (`.open(`) are the
                                // exception: the receiver name
                                // before the dot is exactly what
                                // must not matter.
                                pat.starts_with('.')
                                    || at == 0
                                    || !line[..at]
                                        .chars()
                                        .next_back()
                                        .is_some_and(|c| {
                                            c.is_ascii_alphanumeric()
                                                || c == '_'
                                        })
                            })
                        });
                        if !hit {
                            continue;
                        }
                        if let Some(idx) = ALLOWLIST
                            .iter()
                            .position(|(f, l, _)| *f == rel && *l == trimmed)
                        {
                            if let Some(seen) = allowed_seen.get_mut(idx) {
                                *seen += 1;
                            }
                            continue;
                        }
                        violations.push(format!("{rel}:{}: {trimmed}", i + 1));
                    }
                }
            }
        }
        assert!(
            violations.is_empty(),
            "bare file I/O outside the regular-file \
             primitives (route through etlp_core::\
             open_regular_file* / read_regular_file* / \
             write_regular_file, or allowlist with a reason):\n{}",
            violations.join("\n")
        );
        // Allowlist entries must stay live: a stale entry
        // would silently bless a future identical line.
        for (idx, (file, line, _)) in ALLOWLIST.iter().enumerate() {
            assert_eq!(
                allowed_seen.get(idx).copied().unwrap_or(0),
                1,
                "stale allowlist entry {file}: {line}"
            );
        }
    }
}

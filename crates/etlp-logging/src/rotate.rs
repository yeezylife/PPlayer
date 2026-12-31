//! Size-based log-file rotation.
//!
//! [`RotatingFile`] appends masked log lines to a base file and, once that file
//! would exceed the configured size, shifts the existing files up
//! (`etlp.log` → `etlp.log.1` → … → `etlp.log.{max_files-1}`) and starts a
//! fresh base file. At most `max_files` files are kept; the oldest is dropped.
//!
//! Rotation is deliberately size-driven rather than time-driven: a long-running
//! bridge produces bursts of debug output around playback, so a byte budget
//! bounds disk use far more predictably than a daily cadence.

use std::fs::File;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// Backoff window after a failed rotation so persistent errors (e.g. a locked
/// file on Windows or a directory blocking `.1`) do not turn every log line
/// into a flush/drop/rename/open/stat storm.
const ROTATE_RETRY_BACKOFF: Duration = Duration::from_secs(60);

/// Default per-file size budget, in mebibytes (50 MiB).
pub const DEFAULT_MAX_SIZE_MB: u64 = 50;

/// Smallest accepted per-file size budget, in mebibytes.
pub const MIN_MAX_SIZE_MB: u64 = 20;

/// Largest accepted per-file size budget, in mebibytes.
pub const MAX_MAX_SIZE_MB: u64 = 200;

/// Default number of rotated files kept on disk (the active file plus six
/// historical ones).
pub const DEFAULT_MAX_FILES: usize = 7;

/// Largest accepted number of rotated files.
pub const MAX_MAX_FILES: usize = 14;

/// Rotation policy: the per-file size budget and how many files to keep.
///
/// Construct with [`LogRotation::from_mb`] so the megabyte unit and the
/// supported ranges (size in `[MIN_MAX_SIZE_MB, MAX_MAX_SIZE_MB]`, file count
/// in `[1, MAX_MAX_FILES]`) are applied once.
#[derive(Debug, Clone, Copy)]
pub struct LogRotation {
    /// Maximum size of a single log file, in bytes.
    pub max_size_bytes: u64,
    /// Maximum number of log files to keep (active file included).
    pub max_files: usize,
}

impl Default for LogRotation {
    fn default() -> Self {
        Self::from_mb(DEFAULT_MAX_SIZE_MB, DEFAULT_MAX_FILES)
    }
}

impl LogRotation {
    /// Build a policy from a size in mebibytes and a file count, clamping both
    /// into the supported ranges (size to `[MIN_MAX_SIZE_MB, MAX_MAX_SIZE_MB]`,
    /// file count to `[1, MAX_MAX_FILES]`). The GUI clamps and warns before it
    /// gets here; this is the defensive backstop for a hand-edited config, so a
    /// misconfigured value can neither rotate on every line nor balloon on disk.
    #[must_use]
    pub fn from_mb(max_size_mb: u64, max_files: usize) -> Self {
        Self {
            max_size_bytes: max_size_mb.clamp(MIN_MAX_SIZE_MB, MAX_MAX_SIZE_MB)
                * 1024
                * 1024,
            max_files: max_files.clamp(1, MAX_MAX_FILES),
        }
    }
}

/// A log file that rotates when it grows past [`LogRotation::max_size_bytes`].
pub(crate) struct RotatingFile {
    /// The active (base) file path; rotated files derive their names from it.
    path: PathBuf,
    /// The current write handle. `None` only if (re)opening failed; writes are
    /// then dropped silently so logging never crashes the process.
    file: Option<File>,
    /// Bytes written to the active file so far (drives the rotation decision).
    written: u64,
    rotation: LogRotation,
    /// Earliest time to retry rotation after a failed attempt.
    retry_after: Option<Instant>,
}

impl RotatingFile {
    /// Open `path` for appending, creating parent directories as needed.
    ///
    /// Unlike a truncate-on-open scheme, an existing file is continued so a
    /// restart does not discard recent history; its current length seeds the
    /// rotation counter.
    pub(crate) fn open(path: &Path, rotation: LogRotation) -> io::Result<Self> {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)?;
        }
        let file = etlp_core::open_regular_file_append(path)?;
        let written = file.metadata().map(|m| m.len()).unwrap_or(0);
        Ok(Self {
            path: path.to_path_buf(),
            file: Some(file),
            written,
            rotation,
            retry_after: None,
        })
    }

    /// Replace the rotation policy at runtime (e.g. when the GUI changes it).
    pub(crate) fn set_rotation(&mut self, rotation: LogRotation) {
        self.rotation = rotation;
        self.retry_after = None;
    }

    /// Append `buf`, rotating first when the active file is already at budget.
    ///
    /// Rotation is checked before the write so each file stays within one line
    /// of the budget; an empty active file is never rotated, guaranteeing
    /// forward progress even if a single line exceeds the budget.
    pub(crate) fn write(&mut self, buf: &[u8]) -> io::Result<()> {
        let backoff_active = self
            .retry_after
            .is_some_and(|deadline| Instant::now() < deadline);
        if !backoff_active
            && self.written >= self.rotation.max_size_bytes
            && self.written > 0
        {
            self.rotate()?;
        }
        if let Some(file) = self.file.as_mut() {
            file.write_all(buf)?;
            file.flush()?;
            self.written += buf.len() as u64;
        }
        Ok(())
    }

    /// Shift the existing files up and start a fresh active file.
    ///
    /// The live handle is dropped before any rename so Windows (which forbids
    /// renaming an open file) is satisfied. Rotation is best-effort: if any
    /// rename in the chain fails, the base file is reopened in append mode and
    /// left intact so no log data is lost.
    fn rotate(&mut self) -> io::Result<()> {
        if let Some(file) = self.file.as_mut() {
            file.flush()?;
        }
        // Drop the handle so the base file can be renamed on every platform.
        self.file = None;

        let base_exists = self.path.exists();
        if base_exists && self.rotation.max_files > 1 {
            // Walk from the oldest slot down: …→.6, .5→.6, …,.1→.2.
            for i in (2..self.rotation.max_files).rev() {
                let src = rotated_path(&self.path, i - 1);
                let dst = rotated_path(&self.path, i);
                if src.exists() && std::fs::rename(&src, &dst).is_err() {
                    // Abort rotation rather than risk overwriting the next
                    // slot; keep appending to the existing active file.
                    return self.reopen_append();
                }
            }

            // Base → .1. If this fails (e.g. the file is locked on Windows),
            // then reopen base for append and do not truncate it.
            let dst = rotated_path(&self.path, 1);
            if std::fs::rename(&self.path, &dst).is_err() {
                return self.reopen_append();
            }
        }

        // The base file was moved aside (or max_files == 1, which keeps only
        // the active file): create a fresh active file.
        match etlp_core::open_regular_file_with_options(
            &self.path,
            std::fs::OpenOptions::new()
                .create(true)
                .write(true)
                .truncate(true),
        ) {
            Ok(file) => {
                self.file = Some(file);
                self.written = 0;
                self.retry_after = None;
            }
            Err(e) => {
                // Leave the handle as None; writes are dropped until the next
                // successful open. Arm backoff here too so a failed fresh open
                // cannot trigger an open/rotate retry on every log line.
                self.retry_after = Some(Instant::now() + ROTATE_RETRY_BACKOFF);
                return Err(e);
            }
        }
        Ok(())
    }

    /// Reopen the existing active file in append mode after a failed rotation.
    fn reopen_append(&mut self) -> io::Result<()> {
        self.retry_after = Some(Instant::now() + ROTATE_RETRY_BACKOFF);
        match etlp_core::open_regular_file_append(&self.path) {
            Ok(file) => {
                self.written =
                    file.metadata().map(|m| m.len()).unwrap_or(self.written);
                self.file = Some(file);
                Ok(())
            }
            Err(e) => Err(e),
        }
    }

    /// Empty the active file and delete every rotated file, for a clean slate.
    ///
    /// Truncates in place and rewinds so the next write lands at byte 0 rather
    /// than in a sparse hole left by the old append offset.
    pub(crate) fn clear(&mut self) -> io::Result<()> {
        if let Some(file) = self.file.as_mut() {
            file.flush()?;
        }
        // Open the replacement truncate(true) handle before replacing
        // `self.file` so a failed open keeps the previous handle usable
        // instead of silently dropping all subsequent log writes. On Windows,
        // a handle opened with append(true) only carries FILE_APPEND_DATA, so
        // reopening with write(true).truncate(true) avoids ERROR_ACCESS_DENIED
        // from set_len(0).
        let file = etlp_core::open_regular_file_with_options(
            &self.path,
            std::fs::OpenOptions::new()
                .create(true)
                .write(true)
                .truncate(true),
        )?;
        self.file = Some(file);
        self.written = 0;
        self.retry_after = None;
        for i in 1..self.rotation.max_files {
            let path = rotated_path(&self.path, i);
            if path.exists() {
                let _ = std::fs::remove_file(&path);
            }
        }
        Ok(())
    }
}

/// The path of the `index`-th rotated file: `index == 0` is the base path,
/// higher indices append a `.N` suffix (`etlp.log.1`, `etlp.log.2`, …).
fn rotated_path(base: &Path, index: usize) -> PathBuf {
    if index == 0 {
        return base.to_path_buf();
    }
    let mut name = base.as_os_str().to_owned();
    name.push(format!(".{index}"));
    PathBuf::from(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn from_mb_clamps_into_supported_range() {
        // Below the floor: size rises to 20 MiB, count to 1.
        let r = LogRotation::from_mb(0, 0);
        assert_eq!(r.max_size_bytes, 20 * 1024 * 1024);
        assert_eq!(r.max_files, 1);

        // Above the ceiling: size caps at 200 MiB, count at 14.
        let r = LogRotation::from_mb(1000, 99);
        assert_eq!(r.max_size_bytes, 200 * 1024 * 1024);
        assert_eq!(r.max_files, 14);

        // In range: passed through unchanged.
        let r = LogRotation::from_mb(50, 7);
        assert_eq!(r.max_size_bytes, 50 * 1024 * 1024);
        assert_eq!(r.max_files, 7);
    }

    #[test]
    fn rotated_path_appends_index_suffix() {
        let base = Path::new("/tmp/etlp.log");
        assert_eq!(rotated_path(base, 0), base.to_path_buf());
        assert_eq!(rotated_path(base, 1), PathBuf::from("/tmp/etlp.log.1"));
        assert_eq!(rotated_path(base, 6), PathBuf::from("/tmp/etlp.log.6"));
    }

    #[test]
    fn open_continues_existing_file() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("nested").join("etlp.log");
        {
            let mut rf = RotatingFile::open(&path, LogRotation::default())
                .expect("open");
            rf.write(b"first\n").expect("write");
        }
        {
            let mut rf = RotatingFile::open(&path, LogRotation::default())
                .expect("reopen");
            rf.write(b"second\n").expect("write");
        }
        let body = std::fs::read_to_string(&path).expect("read");
        assert_eq!(body, "first\nsecond\n");
    }

    #[test]
    fn rotation_shifts_files_and_caps_count() {
        // A 1 MiB budget with 3 files kept: each 600 KiB write forces a roll.
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("etlp.log");
        let rotation = LogRotation {
            max_size_bytes: 1024 * 1024,
            max_files: 3,
        };
        let mut rf = RotatingFile::open(&path, rotation).expect("open");

        let chunk = vec![b'x'; 600 * 1024];
        // Tag each chunk so we can identify which file holds which write.
        for &tag in b"ABCDE" {
            let mut line = vec![tag];
            line.extend_from_slice(&chunk);
            rf.write(&line).expect("write");
        }

        // Only the base file and two rotations may exist; .3 must not.
        assert!(path.exists(), "active file present");
        assert!(rotated_path(&path, 1).exists(), ".1 present");
        assert!(rotated_path(&path, 2).exists(), ".2 present");
        assert!(!rotated_path(&path, 3).exists(), ".3 must be discarded");
    }

    #[test]
    fn failed_base_rename_keeps_appending_without_truncation() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("etlp.log");
        let rotation = LogRotation {
            max_size_bytes: 4,
            max_files: 2,
        };
        let mut rf = RotatingFile::open(&path, rotation).expect("open");
        rf.write(b"first\n").expect("write first");

        // Block base -> .1 by making .1 a directory (rename fails on both
        // Unix and Windows).
        let blocker = rotated_path(&path, 1);
        std::fs::create_dir(&blocker).expect("create blocking dir");

        // Exceeds the budget, so rotation is attempted; it must fall back to
        // appending to the current log instead of truncating it, and arm the
        // retry backoff so subsequent writes stay on the append path.
        rf.write(b"second\n").expect("write after failed rotate");
        rf.write(b"third\n").expect("write during backoff");

        let body = std::fs::read_to_string(&path).expect("read active log");
        assert_eq!(body, "first\nsecond\nthird\n");
        assert!(blocker.is_dir(), ".1 placeholder must remain untouched");
        assert!(
            rf.retry_after.is_some(),
            "failed rotation should arm retry backoff"
        );
        std::fs::remove_dir(&blocker).expect("remove blocking dir");
        rf.clear().expect("clear resets backoff");
        assert!(rf.retry_after.is_none());
    }

    #[test]
    fn fresh_open_failure_arms_retry_backoff() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("etlp.log");
        // Make the active path unwritable as a file: opening it for truncation
        // must fail and still arm the rotation backoff.
        std::fs::create_dir(&path).expect("create dir at log path");
        let mut rf = RotatingFile {
            path: path.clone(),
            file: None,
            written: 64,
            rotation: LogRotation {
                max_size_bytes: 4,
                max_files: 1,
            },
            retry_after: None,
        };
        assert!(rf.rotate().is_err());
        assert!(
            rf.retry_after.is_some(),
            "failed fresh open must arm retry backoff"
        );
    }

    #[test]
    fn clear_empties_active_and_removes_rotations() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("etlp.log");
        let rotation = LogRotation {
            max_size_bytes: 1024 * 1024,
            max_files: 3,
        };
        let mut rf = RotatingFile::open(&path, rotation).expect("open");

        let chunk = vec![b'y'; 600 * 1024];
        for _ in 0..4 {
            rf.write(&chunk).expect("write");
        }
        assert!(rotated_path(&path, 1).exists(), ".1 present before clear");

        rf.clear().expect("clear");
        rf.write(b"fresh\n").expect("write after clear");

        let body = std::fs::read_to_string(&path).expect("read");
        assert_eq!(body, "fresh\n", "active file restarts at head");
        assert!(!rotated_path(&path, 1).exists(), ".1 removed");
        assert!(!rotated_path(&path, 2).exists(), ".2 removed");
    }

    #[cfg(unix)]
    #[test]
    fn open_fifo_log_path_fails_fast_instead_of_blocking() {
        // A FIFO at the log path must not wedge startup (or,
        // on reopen, every thread behind the log mutex): the
        // append open rejects it without a reader.
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("etlp.log");
        let status = std::process::Command::new("mkfifo")
            .arg(&path)
            .status()
            .expect("run mkfifo");
        assert!(status.success());
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(
                RotatingFile::open(&path, LogRotation::default()).map(|_| ()),
            );
        });
        let result = rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("open blocked on FIFO log path");
        assert!(result.is_err(), "FIFO log path must error");
    }
}

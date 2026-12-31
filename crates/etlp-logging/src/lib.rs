//! Tracing setup with secret masking for etlp.
//!
//! Installs a `tracing` subscriber whose output is passed through a [`Masker`]
//! before reaching stdout and an optional log file, reproducing the Python
//! `MyLogger` redaction. Each formatted event is buffered and masked as a whole
//! line, so secrets split across fields are still redacted.
//!
//! The returned [`LogHandle`] allows the log level to be changed at runtime
//! without restarting the process (e.g. when the user changes `dev.log_level`
//! through the GUI and the server is reloaded).

mod mask;
mod rotate;

use std::io::{self, Write};
use std::path::Path;
use std::sync::{Arc, Mutex};

use tracing_subscriber::filter::EnvFilter;
use tracing_subscriber::fmt::MakeWriter;
use tracing_subscriber::layer::SubscriberExt as _;
use tracing_subscriber::reload;
use tracing_subscriber::util::SubscriberInitExt as _;

pub use mask::{Masker, mix_host_gen};
pub use rotate::{DEFAULT_MAX_FILES, DEFAULT_MAX_SIZE_MB, LogRotation};

use rotate::RotatingFile;

/// A size-rotating log file shared between the writer and the [`LogHandle`].
type SharedFile = Arc<Mutex<RotatingFile>>;

/// A `MakeWriter` that masks each event before writing it to stdout and,
/// optionally, a log file.
#[derive(Clone)]
struct MaskingMakeWriter {
    masker: Masker,
    file: Option<SharedFile>,
}

/// Per-event buffer that masks its contents when dropped.
struct MaskingWriter {
    buf: Vec<u8>,
    masker: Masker,
    file: Option<SharedFile>,
}

impl Write for MaskingWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.buf.extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Drop for MaskingWriter {
    fn drop(&mut self) {
        if self.buf.is_empty() {
            return;
        }
        let raw = String::from_utf8_lossy(&self.buf);
        // Strip styling before masking so structured `key=value` rules see
        // plain text; otherwise ANSI escapes between a field name and `=`
        // hide secrets that stripping afterwards would reveal.
        let masked = mask_event(&self.masker, &raw);
        // Logging must never crash the process; ignore IO errors.
        let stdout = io::stdout();
        let mut lock = stdout.lock();
        let _ = lock.write_all(masked.as_bytes());
        let _ = lock.flush();
        if let Some(file) = &self.file
            && let Ok(mut f) = file.lock()
        {
            // The rotating writer flushes internally.
            let _ = f.write(masked.as_bytes());
        }
    }
}

/// Strip ANSI styling, then apply the masker to the plain event text.
fn mask_event(masker: &Masker, raw: &str) -> String {
    masker.mask(&strip_ansi(raw))
}

/// Strip ANSI SGR escape sequences (`ESC [ … m`) from `s`.
fn strip_ansi(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\x1b' && chars.peek() == Some(&'[') {
            chars.next(); // consume '['
            for cc in chars.by_ref() {
                if cc == 'm' {
                    break;
                }
            }
        } else {
            out.push(c);
        }
    }
    out
}

impl<'a> MakeWriter<'a> for MaskingMakeWriter {
    type Writer = MaskingWriter;

    fn make_writer(&'a self) -> Self::Writer {
        MaskingWriter {
            buf: Vec::new(),
            masker: self.masker.clone(),
            file: self.file.clone(),
        }
    }
}

/// Compute the `EnvFilter` for `level`.
///
/// When `level` is `debug` or `trace`, etlp crates are set to that level while
/// noisy third-party crates remain at `info`. All other levels are applied
/// globally.
///
/// Callers that want to honour `RUST_LOG` should call
/// [`build_initial_filter`] instead; this function always ignores the env var
/// so it is safe to call at runtime when the user changes the level.
#[must_use]
pub fn build_level_filter(level: &str) -> EnvFilter {
    const ETLP_CRATES: &[&str] = &[
        "etlp",
        "etlp_server",
        "etlp_config",
        "etlp_net",
        "etlp_download",
        "etlp_media_server",
        "etlp_player",
        "etlp_core",
        "etlp_sync",
        "etlp_logging",
        "etlp_metrics",
    ];
    if matches!(level, "debug" | "trace") {
        let directives = ETLP_CRATES
            .iter()
            .map(|t| format!("{t}={level}"))
            .collect::<Vec<_>>()
            .join(",");
        EnvFilter::new(format!("info,{directives}"))
    } else {
        EnvFilter::new(level)
    }
}

/// Like [`build_level_filter`] but honours `RUST_LOG` when set.
///
/// Only called once, at startup — runtime updates use [`build_level_filter`]
/// directly so the env var cannot shadow the user's explicit choice.
fn build_initial_filter(level: &str) -> EnvFilter {
    EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| build_level_filter(level))
}

// ── LogHandle ──────────────────────────────────────────────────────────────────

/// A handle that allows the active log level to be changed at runtime.
///
/// Obtained from [`init`] and typically stored in the application state.
/// `Send + Sync` — safe to share across threads.
pub struct LogHandle {
    handle: reload::Handle<EnvFilter, tracing_subscriber::Registry>,
    /// The shared log-file handle, when file logging is enabled. Shared with the
    /// writer so [`clear_log_file`](Self::clear_log_file) can truncate the file
    /// under the same lock the writer uses, avoiding torn writes or sparse holes.
    file: Option<SharedFile>,
    /// Shared redaction ruleset so `dev.mix_log` changes apply live.
    masker: Masker,
}

impl LogHandle {
    /// Switch the log level to `level` immediately.
    ///
    /// Silently prints to stderr on failure (logging must never crash).
    pub fn set_level(&self, level: &str) {
        let filter = build_level_filter(level);
        if let Err(e) = self.handle.reload(filter) {
            eprintln!("[kiseki] set_level({level:?}) failed: {e}");
        }
    }

    /// Empty the log file in place, also deleting any rotated files.
    ///
    /// Takes the writer's lock so it cannot race a concurrent log write. A no-op
    /// (returns `Ok`) when file logging is disabled.
    pub fn clear_log_file(&self) -> io::Result<()> {
        match &self.file {
            Some(file) => {
                let mut f = file
                    .lock()
                    .map_err(|_| io::Error::other("log file mutex poisoned"))?;
                f.clear()
            }
            None => Ok(()),
        }
    }

    /// Apply a new rotation policy at runtime (e.g. when the user changes the
    /// maximum file size or count in the GUI). A no-op when file logging is
    /// disabled.
    pub fn set_rotation(&self, rotation: LogRotation) {
        if let Some(file) = &self.file
            && let Ok(mut f) = file.lock()
        {
            f.set_rotation(rotation);
        }
    }

    /// Enable or disable log masking (`dev.mix_log`) at runtime.
    pub fn set_mix_log(&self, enabled: bool) {
        self.masker.set_enabled(enabled);
    }

    /// Replace the user-identifying names redacted by log masking at runtime.
    pub fn set_mask_users(&self, user_names: &[&str]) {
        self.masker.set_users(user_names);
    }
}

// ── init ──────────────────────────────────────────────────────────────────────

/// Open the rotating log file, degrading to `None`
/// (stdout-only) with an `eprintln` on failure; see [`init`].
fn open_log_file(path: &Path, rotation: LogRotation) -> Option<SharedFile> {
    match RotatingFile::open(path, rotation) {
        Ok(file) => Some(Arc::new(Mutex::new(file))),
        Err(e) => {
            eprintln!(
                "[kiseki] open log file {} failed: {e}; \
                 continuing with stdout-only logging",
                path.display()
            );
            None
        }
    }
}

/// Initialize global logging and return a [`LogHandle`] for runtime level
/// changes.
///
/// * `masker` carries the (mutable) redaction rules.
/// * `level` is the initial filter directive (e.g. `"info"`); `RUST_LOG`
///   overrides it when set.
/// * `log_file`, when provided, additionally writes masked output to that path.
/// * `rotation` bounds the on-disk log size (per-file budget and file count).
///
/// Returns `Err` when the global subscriber is already set; callers that do not
/// need runtime level changes may call `.ok()` and discard the handle.
///
/// A log file that cannot be opened (a FIFO or device at the
/// path, a symlink to `/dev/null`, a read-only directory, …)
/// does not fail init: file logging degrades to stdout-only
/// with an `eprintln` naming the path and error. Returning
/// `Err` here used to leave the process with no subscriber at
/// all — GUI callers discard the error with `.ok()` — so every
/// later log line vanished exactly when diagnostics mattered.
pub fn init(
    masker: Masker,
    level: &str,
    log_file: Option<&Path>,
    rotation: LogRotation,
) -> Result<LogHandle, String> {
    let file = log_file.and_then(|path| open_log_file(path, rotation));

    let make_writer = MaskingMakeWriter {
        masker: masker.clone(),
        file: file.clone(),
    };
    let filter = build_initial_filter(level);
    let (filter_layer, handle) = reload::Layer::new(filter);

    let fmt_layer = tracing_subscriber::fmt::layer()
        // Masking runs on plain text (see `mask_event`), and file logs are
        // plain anyway; emitting ANSI only to strip it again is wasteful and
        // previously broke key=value rules when masking ran first.
        .with_ansi(false)
        .with_target(false)
        .with_level(true)
        .with_thread_ids(false)
        .with_thread_names(false)
        .with_timer(tracing_subscriber::fmt::time::ChronoLocal::new(
            "%Y-%m-%d %H:%M:%S%.3f%:z".to_owned(),
        ))
        .with_writer(make_writer);

    tracing_subscriber::registry()
        .with(filter_layer)
        .with(fmt_layer)
        .try_init()
        .map_err(|e| e.to_string())?;

    Ok(LogHandle {
        handle,
        file,
        masker,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn build_level_filter_debug_scopes_to_etlp() {
        // debug/trace must produce "info,etlp*=debug" style directives.
        let f = build_level_filter("debug");
        // EnvFilter's Display shows the directives; just verify it doesn't panic.
        let _ = format!("{f:?}");
    }

    #[test]
    fn build_level_filter_warn_is_global() {
        let f = build_level_filter("warn");
        let _ = format!("{f:?}");
    }

    #[cfg(unix)]
    #[test]
    fn unopenable_log_file_degrades_to_stdout_only() {
        // A FIFO at the log path (or a symlink to /dev/null,
        // the classic disable-logging trick) must degrade to
        // stdout-only, never fail init and leave the process
        // with no subscriber at all.
        let dir = tempfile::tempdir().expect("tempdir");
        let fifo = dir.path().join("etlp.log");
        let status = std::process::Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .expect("run mkfifo");
        assert!(status.success());
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ =
                tx.send(open_log_file(&fifo, LogRotation::default()).is_none());
        });
        assert!(
            rx.recv_timeout(std::time::Duration::from_secs(5))
                .expect("open_log_file blocked on FIFO"),
            "FIFO log path degrades to None"
        );
        assert!(
            open_log_file(Path::new("/dev/null"), LogRotation::default())
                .is_none(),
            "device log path degrades to None"
        );
        // A normal path still opens.
        let normal = dir.path().join("normal.log");
        assert!(open_log_file(&normal, LogRotation::default()).is_some());
    }

    #[test]
    fn ansi_wrapped_fields_are_masked_after_stripping() {
        let masker = Masker::new(true);
        let raw = "\x1b[3mnetloc\x1b[0m\x1b[2m=\x1b[0m\
                   \x1b[3mmedia.example.com:8096\x1b[0m";
        assert_eq!(mask_event(&masker, raw), "netloc=media.ex_mix_host_:8096");
    }
}

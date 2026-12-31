//! Standard platform directories for Kiseki files.
//!
//! | Platform | Config                 | Data                      |
//! |----------|------------------------|---------------------------|
//! | Linux    | `$XDG_CONFIG_HOME/kiseki` (→ `~/.config/kiseki`) | `$XDG_DATA_HOME/kiseki` (→ `~/.local/share/kiseki`) |
//! | macOS    | `~/.config/kiseki`     | `~/.local/share/kiseki`   |
//! | Windows  | `%APPDATA%\kiseki`     | `%LOCALAPPDATA%\kiseki`   |
//! | Windows Portable | `<exe_dir>\config` | `<exe_dir>\data` |
//!
//! macOS deliberately uses XDG-style paths instead of `~/Library/Application Support`
//! so configuration files are easy to locate and edit from a terminal.
//!
//! **Windows Portable mode** is detected when a `portable.bin` marker file or
//! an existing `config/` directory is found alongside the executable. In that
//! mode all paths are relative to the exe directory so the entire installation
//! is self-contained and can be moved freely.

use std::path::PathBuf;
#[cfg(target_os = "windows")]
use std::sync::OnceLock;

const APP_NAME: &str = "kiseki";
const LEGACY_APP_NAME: &str = "etlp";
const MIGRATED_FROM_ETLP_MARKER: &str = ".migrated_from_etlp";

/// Environment variable that distinguishes the packaged GUI app from the CLI
/// binary. Set to `"app"` by the Tauri entry point before any threads spawn;
/// absent or any other value means CLI binary.
pub const ENV_RUNTIME: &str = "ETLP_RUNTIME";

/// Environment variable set to `"1"` when the app starts in Windows Portable
/// mode. Child processes (e.g. `updater.exe`) can read it to know the layout.
pub const ENV_PORTABLE: &str = "ETLP_PORTABLE";

/// Whether the current process was launched as the CLI binary or the GUI app.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RuntimeMode {
    Binary,
    App,
}

impl RuntimeMode {
    /// Read the current mode from [`ENV_RUNTIME`]. Defaults to `Binary`.
    #[must_use]
    pub fn detect() -> Self {
        if std::env::var(ENV_RUNTIME).as_deref() == Ok("app") {
            Self::App
        } else {
            Self::Binary
        }
    }

    #[must_use]
    pub fn is_app(self) -> bool {
        self == Self::App
    }
}

// macOS: prefer XDG-style dirs over ~/Library/Application Support.
// All other platforms delegate to the `dirs` crate which already follows XDG
// on Linux and uses %APPDATA% / %LOCALAPPDATA% on Windows.
#[cfg(target_os = "macos")]
fn base_config() -> Option<PathBuf> {
    dirs::home_dir().map(|h| h.join(".config"))
}

#[cfg(not(target_os = "macos"))]
fn base_config() -> Option<PathBuf> {
    dirs::config_dir()
}

#[cfg(target_os = "macos")]
fn base_data() -> Option<PathBuf> {
    dirs::home_dir().map(|h| h.join(".local").join("share"))
}

#[cfg(not(target_os = "macos"))]
fn base_data() -> Option<PathBuf> {
    dirs::data_dir()
}

/// Returns the executable's parent directory when the process is running in
/// Windows Portable mode, or `None` otherwise.
///
/// Portable mode is declared by either a `portable.bin` marker file or an
/// existing `config/` directory alongside the exe. The marker-file form is
/// preferred for fresh installations; the directory form ensures an existing
/// portable install keeps working after the marker is removed.
///
/// Additionally the exe directory must be writable by the current process.
/// Locations like `C:\` (root) or `C:\Program Files\` require elevation and
/// cannot host self-contained data; in those cases the function returns `None`
/// so config and data fall back to the standard `%APPDATA%` / `%LOCALAPPDATA%`
/// paths where writes are always permitted.
///
/// The result is cached via [`OnceLock`] so the writability probe (one temp
/// file create+delete) runs at most once per process.
///
/// Only ever returns `Some` on Windows; other platforms always return `None`.
#[cfg(target_os = "windows")]
fn portable_root() -> Option<PathBuf> {
    static CACHE: OnceLock<Option<PathBuf>> = OnceLock::new();
    CACHE
        .get_or_init(|| {
            let exe = std::env::current_exe().ok()?;
            let exe_dir = exe.parent()?;
            if (exe_dir.join("portable.bin").exists()
                || exe_dir.join("config").is_dir())
                && is_dir_writable(exe_dir)
            {
                return Some(exe_dir.to_path_buf());
            }
            None
        })
        .clone()
}

/// Returns `true` when a temporary file can be created inside `dir`.
///
/// Used to verify that the exe directory is actually writable before committing
/// to Windows Portable mode. The probe file is removed immediately on success.
#[cfg(target_os = "windows")]
fn is_dir_writable(dir: &std::path::Path) -> bool {
    let probe = dir.join(".kiseki_write_probe");
    match etlp_core::write_regular_file(&probe, b"") {
        Ok(_) => {
            let _ = std::fs::remove_file(&probe);
            true
        }
        Err(_) => false,
    }
}

/// Returns `true` when a `portable.bin` marker file exists alongside the
/// current executable, indicating the user intends Windows Portable mode.
///
/// Unlike [`is_portable`], this does **not** check write access. It is used
/// by the GUI to detect intent before falling back to `%APPDATA%`, so the app
/// can request UAC elevation rather than silently switching paths.
///
/// Always `false` on non-Windows platforms.
#[must_use]
pub fn portable_requested() -> bool {
    #[cfg(target_os = "windows")]
    {
        std::env::current_exe()
            .ok()
            .and_then(|exe| {
                exe.parent().map(|d| d.join("portable.bin").exists())
            })
            .unwrap_or(false)
    }
    #[cfg(not(target_os = "windows"))]
    false
}

/// Returns `true` when the process is running in Windows Portable mode.
///
/// Always `false` on non-Windows platforms.
#[must_use]
pub fn is_portable() -> bool {
    #[cfg(target_os = "windows")]
    {
        portable_root().is_some()
    }
    #[cfg(not(target_os = "windows"))]
    false
}

/// Config directory: stores `config.toml`, Trakt/BGM credentials.
///
/// On Windows Portable this is `<exe_dir>\config`; elsewhere it is the
/// platform-standard location. Returns `None` only when the path cannot be
/// determined.
#[must_use]
pub fn config_dir() -> Option<PathBuf> {
    #[cfg(target_os = "windows")]
    if let Some(root) = portable_root() {
        return Some(root.join("config"));
    }
    base_config().map(|d| d.join(APP_NAME))
}

/// Data directory: the root for all runtime files. Sub-directories organise the
/// content: `log/` (kiseki.log, mpv.log), `cache/` (per-feature caches such as
/// `cache/bangumi/`), `backup/` (config backup archives), plus credential files
/// (`device_id`, `trakt_token.json`) kept at the root.
///
/// On Windows Portable this is `<exe_dir>\data`; elsewhere it is the
/// platform-standard location.
#[must_use]
pub fn data_dir() -> Option<PathBuf> {
    #[cfg(target_os = "windows")]
    if let Some(root) = portable_root() {
        return Some(root.join("data"));
    }
    base_data().map(|d| d.join(APP_NAME))
}

/// Update staging directory used exclusively by Windows Portable mode.
///
/// Returns `Some(<exe_dir>\update)` when [`is_portable()`] is `true`, otherwise
/// `None`. The caller is responsible for creating the directory before use.
#[must_use]
pub fn portable_update_dir() -> Option<PathBuf> {
    #[cfg(target_os = "windows")]
    {
        portable_root().map(|r| r.join("update"))
    }
    #[cfg(not(target_os = "windows"))]
    None
}

/// `log/` sub-directory under `base` — holds `kiseki.log` and `mpv.log`.
#[must_use]
pub fn log_dir_in(base: &std::path::Path) -> PathBuf {
    base.join("log")
}

/// `cache/` sub-directory under `base` — root for per-feature caches.
#[must_use]
pub fn cache_dir_in(base: &std::path::Path) -> PathBuf {
    base.join("cache")
}

/// `cache/<name>/` sub-directory under `base` for one feature's cache files.
#[must_use]
pub fn cache_subdir_in(base: &std::path::Path, name: &str) -> PathBuf {
    cache_dir_in(base).join(name)
}

/// `backup/` sub-directory under `base` — holds config backup archives.
#[must_use]
pub fn backup_dir_in(base: &std::path::Path) -> PathBuf {
    base.join("backup")
}

/// `log/` directory under the platform data dir.
#[must_use]
pub fn log_dir() -> Option<PathBuf> {
    data_dir().map(|d| log_dir_in(&d))
}

/// `cache/` directory under the platform data dir.
#[must_use]
pub fn cache_dir() -> Option<PathBuf> {
    data_dir().map(|d| cache_dir_in(&d))
}

/// `backup/` directory under the platform data dir.
#[must_use]
pub fn backup_dir() -> Option<PathBuf> {
    data_dir().map(|d| backup_dir_in(&d))
}

/// Ensure a directory exists, creating all missing ancestors.
///
/// Returns the directory path on success so callers can chain it.
pub fn ensure_dir(dir: &std::path::Path) -> std::io::Result<&std::path::Path> {
    std::fs::create_dir_all(dir)?;
    Ok(dir)
}

/// Losslessly migrate legacy non-portable `etlp` config and data directories
/// into the new `kiseki` directories on first startup.
///
/// Must be called before any directory creation, config load, or log file open.
/// No-op in Windows Portable mode (portable installations keep `<exe_dir>\config`
/// and `<exe_dir>\data` in place).
///
/// Idempotent and non-destructive:
/// - Guarded by a `.migrated_from_etlp` marker file inside each target dir
///   (steady-state cost is a single `stat()`).
/// - Works even when the target `kiseki` directory already exists (e.g. created
///   by an installer hook or an interrupted launch).
/// - Never overwrites files that already exist in the `kiseki` directory.
/// - Never deletes the legacy `etlp` directory so rollback remains safe.
pub fn migrate_legacy_etlp_dirs() {
    if is_portable() {
        return;
    }
    if let Some(cfg_base) = base_config() {
        migrate_legacy_dir_pair(
            &cfg_base.join(LEGACY_APP_NAME),
            &cfg_base.join(APP_NAME),
        );
    }
    if let Some(data_base) = base_data() {
        migrate_legacy_dir_pair(
            &data_base.join(LEGACY_APP_NAME),
            &data_base.join(APP_NAME),
        );
    }
}

fn migrate_legacy_dir_pair(
    old_dir: &std::path::Path,
    new_dir: &std::path::Path,
) {
    if old_dir == new_dir {
        return;
    }
    let marker = new_dir.join(MIGRATED_FROM_ETLP_MARKER);
    if marker.exists() || !old_dir.is_dir() {
        return;
    }
    if let Err(e) = std::fs::create_dir_all(new_dir) {
        eprintln!(
            "[kiseki] legacy migration create dir failed: path={} error={e}",
            new_dir.display()
        );
        return;
    }
    let all_ok = copy_missing_tree(old_dir, new_dir);
    if all_ok && let Err(e) = etlp_core::write_regular_file(&marker, b"1") {
        eprintln!(
            "[kiseki] legacy migration marker write failed: path={} error={e}",
            marker.display()
        );
    }
}

/// Recursively copy regular files and directories from `src` to `dst` without
/// overwriting any existing entries in `dst`. A symlink to a regular file
/// is copied through (dotfiles setups link `config.toml` into a synced
/// repo; skipping it would seal the marker over a fresh default config
/// and silently lose the user's settings), while a symlink to a
/// directory or a non-regular file — like a direct non-regular entry —
/// is not migrated and keeps the marker unwritten. Returns `true` when
/// every entry was copied (or already existed) cleanly.
fn copy_missing_tree(src: &std::path::Path, dst: &std::path::Path) -> bool {
    let Ok(entries) = std::fs::read_dir(src) else {
        return false;
    };
    let mut all_ok = true;
    for entry in entries {
        let Ok(entry) = entry else {
            all_ok = false;
            continue;
        };
        let name = entry.file_name();
        if name == MIGRATED_FROM_ETLP_MARKER {
            continue;
        }
        let Ok(ft) = entry.file_type() else {
            all_ok = false;
            continue;
        };
        let from = entry.path();
        let to = dst.join(&name);
        if ft.is_dir() {
            if let Err(e) = std::fs::create_dir_all(&to) {
                eprintln!(
                    "[kiseki] legacy migration mkdir failed: path={} error={e}",
                    to.display()
                );
                all_ok = false;
                continue;
            }
            if !copy_missing_tree(&from, &to) {
                all_ok = false;
            }
        } else if ft.is_file() || ft.is_symlink() {
            // Not `fs::copy`: the entry was a regular file (or a
            // symlink, copied through to its regular-file
            // target) at enumeration, but the path can be
            // swapped for a FIFO (or a symlink to one) before
            // the copy opens it, and a bare open would block
            // startup — this migration runs before any config
            // load or log file exists, so the hang would be
            // silent and repeat on every launch (the marker is
            // never written). A symlink to a directory or a
            // non-regular file errors in the same helper, so
            // `all_ok` stays false and the marker never seals
            // over an unmigrated entry; an already-migrated
            // regular destination still counts as done without
            // opening the source (see
            // `classify_existing_destination`).
            if let Err(e) = copy_regular_file_missing(&from, &to) {
                eprintln!(
                    "[kiseki] legacy migration copy failed: from={} to={} error={e}",
                    from.display(),
                    to.display()
                );
                all_ok = false;
            }
        } else {
            // Direct non-regular entry (FIFO, socket, device):
            // not migrated, so the marker must not seal over it
            // either — same closure as the symlink shapes above.
            eprintln!(
                "[kiseki] legacy migration skips non-regular entry: {}",
                from.display()
            );
            all_ok = false;
        }
    }
    all_ok
}

/// Move legacy flat-layout runtime files into the new sub-directory layout.
///
/// Earlier versions wrote `etlp.log`, `mpv.log` and `bangumi_subjects.json`
/// directly under `base`. This relocates them into `log/` and `cache/bangumi/`.
/// Idempotent: a file is only moved when it still exists at the old location and
/// no file already occupies the new one, so repeated calls are safe no-ops.
pub fn migrate_layout(base: &std::path::Path) {
    let log = log_dir_in(base);
    relocate(&base.join("etlp.log"), &log.join("etlp.log"));
    relocate(&base.join("mpv.log"), &log.join("mpv.log"));

    let bangumi = cache_subdir_in(base, "bangumi");
    relocate(
        &base.join("bangumi_subjects.json"),
        &bangumi.join("bangumi_subjects.json"),
    );
}

/// Move `from` to `to`, creating `to`'s parent. No-op when `from` is missing or
/// `to` already exists. Falls back to copy+remove across filesystems.
fn relocate(from: &std::path::Path, to: &std::path::Path) {
    if !from.is_file() || to.exists() {
        return;
    }
    if let Some(parent) = to.parent()
        && std::fs::create_dir_all(parent).is_err()
    {
        return;
    }
    if std::fs::rename(from, to).is_ok() {
        return;
    }
    // Cross-device rename fails with EXDEV; fall back to copy then delete.
    // Same non-regular-file closure as the legacy tree copy: a
    // path swapped for a FIFO after the `is_file` check must
    // error, not block startup on open. Only a copy this call
    // actually made (`Ok(true)`) earns deleting the source; a
    // destination that appeared meanwhile is preserved as-is.
    if matches!(copy_regular_file_missing(from, to), Ok(true)) {
        let _ = std::fs::remove_file(from);
    }
}

/// Classify an already-present destination before the source
/// is opened: `Ok(None)` when `to` is absent and the copy may
/// proceed, `Ok(Some(false))` when a regular file already
/// occupies `to` (directly or through a symlink), and `Err`
/// for anything else. The distinction decides whether the
/// migration marker may seal the state: an existing regular
/// file counts as migrated even when the legacy source has
/// since become unreadable or vanished, while a directory,
/// FIFO or dangling symlink at `to` must keep the marker
/// unwritten so a later launch can retry once it is removed.
fn classify_existing_destination(
    to: &std::path::Path,
) -> std::io::Result<Option<bool>> {
    let metadata = match std::fs::symlink_metadata(to) {
        Ok(metadata) => metadata,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Ok(None);
        }
        Err(e) => return Err(e),
    };
    let file_type = metadata.file_type();
    if file_type.is_file() {
        return Ok(Some(false));
    }
    if file_type.is_symlink() {
        // `metadata` follows the link without opening it, so a
        // FIFO target cannot block; a dangling or looping link
        // errors here and likewise blocks the marker.
        if std::fs::metadata(to)?.is_file() {
            return Ok(Some(false));
        }
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::InvalidData,
        format!(
            "migration destination exists and is not a regular file: {}",
            to.display()
        ),
    ))
}

/// Remove a partial destination after a failed copy. Source
/// permissions are applied before any bytes land, so a
/// read-only source leaves a read-only partial file — and on
/// Windows `DeleteFile` refuses read-only files, which would
/// strand the partial copy for the next launch to mistake
/// for a completed migration. Clear the read-only flag
/// through the still-open handle first, then delete.
fn remove_partial_destination(
    dest: std::fs::File,
    to: &std::path::Path,
    permissions: &std::fs::Permissions,
) {
    // Windows only: on Unix deletion depends on the parent
    // directory, and `set_readonly(false)` there would widen
    // the partial file's mode instead of just clearing a flag.
    #[cfg(windows)]
    {
        let mut writable = permissions.clone();
        writable.set_readonly(false);
        let _ = dest.set_permissions(writable);
    }
    #[cfg(not(windows))]
    let _ = permissions;
    drop(dest);
    let _ = std::fs::remove_file(to);
}

/// Copy `from` to `to` only when `to` does not already exist,
/// reading through [`etlp_core::open_regular_file`] so a
/// non-regular source (FIFO, device, symlink to either) is
/// rejected promptly instead of blocking on open — the
/// enumeration/`is_file` checks at the call sites cannot bind
/// the path against a swap before the open. Returns `Ok(true)`
/// when this call created `to`, `Ok(false)` when a regular
/// file already occupied `to` (see
/// [`classify_existing_destination`]; a dangling symlink is
/// an error, never written through). Source permissions are
/// applied to the new file before any bytes land, so a
/// migrated token/config file never sits at the default mode
/// wider than its source; a failed copy removes the partial
/// destination so the next launch retries cleanly.
fn copy_regular_file_missing(
    from: &std::path::Path,
    to: &std::path::Path,
) -> std::io::Result<bool> {
    use std::io::Write as _;
    if let Some(done) = classify_existing_destination(to)? {
        return Ok(done);
    }
    let mut source = etlp_core::open_regular_file(from)?;
    let permissions = source.metadata()?.permissions();
    let mut dest = match etlp_core::open_regular_file_with_options(
        to,
        std::fs::OpenOptions::new().write(true).create_new(true),
    ) {
        Ok(dest) => dest,
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            // Appeared between the classification and the
            // create: only a regular file counts as migrated.
            return match classify_existing_destination(to)? {
                Some(done) => Ok(done),
                None => Err(e),
            };
        }
        Err(e) => return Err(e),
    };
    let copied = dest
        .set_permissions(permissions.clone())
        .and_then(|()| std::io::copy(&mut source, &mut dest))
        .and_then(|_| dest.flush());
    if let Err(e) = copied {
        remove_partial_destination(dest, to, &permissions);
        return Err(e);
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn is_portable_false_on_non_windows() {
        // On non-Windows platforms portable mode can never be active.
        #[cfg(not(target_os = "windows"))]
        assert!(!is_portable());
    }

    #[test]
    fn portable_update_dir_none_on_non_windows() {
        #[cfg(not(target_os = "windows"))]
        assert!(portable_update_dir().is_none());
    }

    #[test]
    fn migrate_layout_relocates_legacy_files() {
        let dir = tempfile::tempdir().expect("tempdir");
        let base = dir.path();
        std::fs::write(base.join("etlp.log"), b"app").expect("write log");
        std::fs::write(base.join("mpv.log"), b"mpv").expect("write mpv");
        std::fs::write(base.join("bangumi_subjects.json"), b"{}")
            .expect("write cache");

        migrate_layout(base);

        assert!(log_dir_in(base).join("etlp.log").is_file());
        assert!(log_dir_in(base).join("mpv.log").is_file());
        assert!(
            cache_subdir_in(base, "bangumi")
                .join("bangumi_subjects.json")
                .is_file()
        );
        // Old locations are emptied out.
        assert!(!base.join("etlp.log").exists());
        assert!(!base.join("mpv.log").exists());
    }

    #[test]
    fn migrate_layout_is_idempotent_and_preserves_new_files() {
        let dir = tempfile::tempdir().expect("tempdir");
        let base = dir.path();
        // A file already in the new location must not be overwritten.
        let new_log = log_dir_in(base);
        std::fs::create_dir_all(&new_log).expect("mkdir log");
        std::fs::write(new_log.join("etlp.log"), b"new").expect("write new");
        std::fs::write(base.join("etlp.log"), b"old").expect("write old");

        migrate_layout(base);
        migrate_layout(base); // second call is a no-op

        let content =
            std::fs::read(new_log.join("etlp.log")).expect("read new");
        assert_eq!(content, b"new", "existing new-location file preserved");
        // The legacy file is left untouched when the target already exists.
        assert!(base.join("etlp.log").is_file());
    }

    #[test]
    fn migrate_legacy_dir_pair_copies_even_when_empty_new_dir_exists() {
        let root = tempfile::tempdir().expect("tempdir");
        let old_dir = root.path().join("etlp");
        let new_dir = root.path().join("kiseki");

        // Pre-create an empty target directory (e.g. created by an installer hook).
        std::fs::create_dir_all(&new_dir).expect("mkdir new");
        std::fs::create_dir_all(old_dir.join("cache").join("bangumi"))
            .expect("mkdir cache");
        std::fs::create_dir_all(old_dir.join("backup")).expect("mkdir backup");
        std::fs::write(old_dir.join("config.toml"), b"player = \"mpv\"\n")
            .expect("write config");
        std::fs::write(old_dir.join("trakt_token.json"), b"{\"a\":1}")
            .expect("write trakt");
        std::fs::write(old_dir.join("device_id"), b"dev-123")
            .expect("write device_id");
        std::fs::write(old_dir.join("active_sessions.json"), b"{}")
            .expect("write sessions");
        std::fs::write(
            old_dir
                .join("cache")
                .join("bangumi")
                .join("bangumi_subjects.json"),
            b"{\"1\":{}}",
        )
        .expect("write bgm cache");
        std::fs::write(
            old_dir.join("backup").join("etlp-backup-2026.zip"),
            b"zip",
        )
        .expect("write backup");

        migrate_legacy_dir_pair(&old_dir, &new_dir);

        assert_eq!(
            std::fs::read(new_dir.join("config.toml")).expect("read config"),
            b"player = \"mpv\"\n"
        );
        assert_eq!(
            std::fs::read(new_dir.join("trakt_token.json"))
                .expect("read trakt"),
            b"{\"a\":1}"
        );
        assert_eq!(
            std::fs::read(new_dir.join("device_id")).expect("read device_id"),
            b"dev-123"
        );
        assert!(new_dir.join("active_sessions.json").is_file());
        assert!(
            new_dir
                .join("cache")
                .join("bangumi")
                .join("bangumi_subjects.json")
                .is_file()
        );
        assert!(
            new_dir
                .join("backup")
                .join("etlp-backup-2026.zip")
                .is_file()
        );
        assert!(new_dir.join(MIGRATED_FROM_ETLP_MARKER).is_file());
        // Legacy directory is preserved untouched as rollback safety net.
        assert!(old_dir.join("config.toml").is_file());
    }

    #[test]
    fn migrate_legacy_dir_pair_preserves_existing_and_skips_after_marker() {
        let root = tempfile::tempdir().expect("tempdir");
        let old_dir = root.path().join("etlp");
        let new_dir = root.path().join("kiseki");
        std::fs::create_dir_all(&old_dir).expect("mkdir old");
        std::fs::create_dir_all(&new_dir).expect("mkdir new");

        std::fs::write(old_dir.join("config.toml"), b"old").expect("write old");
        std::fs::write(old_dir.join("device_id"), b"legacy-id")
            .expect("write id");
        std::fs::write(new_dir.join("config.toml"), b"new").expect("write new");

        migrate_legacy_dir_pair(&old_dir, &new_dir);

        // Pre-existing file in target is never overwritten; missing file is filled in.
        assert_eq!(
            std::fs::read(new_dir.join("config.toml")).expect("read config"),
            b"new"
        );
        assert_eq!(
            std::fs::read(new_dir.join("device_id")).expect("read id"),
            b"legacy-id"
        );
        assert!(new_dir.join(MIGRATED_FROM_ETLP_MARKER).is_file());

        // Subsequent runs are skipped once the marker exists.
        std::fs::write(old_dir.join("later.txt"), b"ignored")
            .expect("write later");
        migrate_legacy_dir_pair(&old_dir, &new_dir);
        assert!(!new_dir.join("later.txt").exists());
    }

    #[test]
    fn migrate_legacy_dir_pair_skips_when_old_dir_missing() {
        let root = tempfile::tempdir().expect("tempdir");
        let old_dir = root.path().join("etlp");
        let new_dir = root.path().join("kiseki");

        migrate_legacy_dir_pair(&old_dir, &new_dir);
        assert!(!new_dir.exists());
    }

    #[test]
    fn copy_regular_file_missing_preserves_existing_and_permissions() {
        let dir = tempfile::tempdir().expect("tempdir");
        let from = dir.path().join("config.toml");
        let to = dir.path().join("copied.toml");
        std::fs::write(&from, b"secret").expect("write source");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(
                &from,
                std::fs::Permissions::from_mode(0o600),
            )
            .expect("chmod source");
        }
        assert!(copy_regular_file_missing(&from, &to).expect("copy"));
        assert_eq!(std::fs::read(&to).expect("read copy"), b"secret");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::metadata(&to)
                .expect("copy metadata")
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o600, "migrated file keeps source mode");
        }
        // Second copy is a no-op, never an overwrite.
        std::fs::write(&from, b"changed").expect("rewrite source");
        assert!(!copy_regular_file_missing(&from, &to).expect("recopy"));
        assert_eq!(std::fs::read(&to).expect("read copy"), b"secret");
    }

    #[cfg(unix)]
    #[test]
    fn copy_regular_file_missing_rejects_fifo_without_blocking() {
        // The swap shape: enumeration saw a regular file, the
        // path is a FIFO (or a symlink to one) by copy time.
        // A bare `fs::copy` would block startup on open; the
        // helper must error promptly and create nothing. Run
        // on a thread so a regression fails instead of hanging
        // the suite.
        let dir = tempfile::tempdir().expect("tempdir");
        let fifo = dir.path().join("config.toml");
        let status = std::process::Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .expect("run mkfifo");
        assert!(status.success(), "mkfifo {}", fifo.display());
        let link = dir.path().join("linked.toml");
        std::os::unix::fs::symlink(&fifo, &link).expect("symlink to FIFO");
        for source in [fifo, link] {
            let to = dir.path().join("copied.toml");
            let (tx, rx) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                let _ = tx.send(copy_regular_file_missing(&source, &to));
            });
            let err = rx
                .recv_timeout(std::time::Duration::from_secs(5))
                .expect("copy blocked (FIFO regression?)")
                .expect_err("FIFO source must not copy");
            assert_eq!(err.kind(), std::io::ErrorKind::InvalidData);
            assert!(!dir.path().join("copied.toml").exists());
        }
    }

    #[test]
    fn copy_regular_file_missing_existing_dest_skips_bad_source() {
        // Destination already migrated: the source is never
        // opened, so a source deleted (or swapped) after
        // enumeration cannot keep the marker unwritten.
        let dir = tempfile::tempdir().expect("tempdir");
        let to = dir.path().join("config.toml");
        std::fs::write(&to, b"new").expect("write dest");
        let missing = dir.path().join("gone.toml");
        assert!(!copy_regular_file_missing(&missing, &to).expect("skip"));
        assert_eq!(std::fs::read(&to).expect("read dest"), b"new");
    }

    #[cfg(unix)]
    #[test]
    fn copy_regular_file_missing_existing_dest_skips_fifo_source() {
        let dir = tempfile::tempdir().expect("tempdir");
        let to = dir.path().join("config.toml");
        std::fs::write(&to, b"new").expect("write dest");
        let fifo = dir.path().join("legacy.toml");
        let status = std::process::Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .expect("run mkfifo");
        assert!(status.success(), "mkfifo {}", fifo.display());
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(copy_regular_file_missing(&fifo, &to));
        });
        assert!(
            !rx.recv_timeout(std::time::Duration::from_secs(5))
                .expect("copy blocked (FIFO regression?)")
                .expect("existing dest skips FIFO source")
        );
    }

    #[test]
    fn copy_regular_file_missing_rejects_nonregular_dest() {
        // A directory (or FIFO / dangling symlink) at the
        // destination is not a completed migration: error so
        // the marker stays unwritten and a later launch can
        // retry once the obstruction is removed.
        let dir = tempfile::tempdir().expect("tempdir");
        let from = dir.path().join("legacy.toml");
        std::fs::write(&from, b"old").expect("write source");
        let dest_dir = dir.path().join("config.toml");
        std::fs::create_dir(&dest_dir).expect("mkdir dest");
        let err = copy_regular_file_missing(&from, &dest_dir)
            .expect_err("directory dest must not count as migrated");
        assert_eq!(err.kind(), std::io::ErrorKind::InvalidData);
        assert!(dest_dir.is_dir(), "dest directory untouched");
        #[cfg(unix)]
        {
            let fifo = dir.path().join("fifo.toml");
            let status = std::process::Command::new("mkfifo")
                .arg(&fifo)
                .status()
                .expect("run mkfifo");
            assert!(status.success(), "mkfifo {}", fifo.display());
            let dangling = dir.path().join("dangling.toml");
            std::os::unix::fs::symlink(dir.path().join("absent"), &dangling)
                .expect("dangling symlink");
            for dest in [fifo, dangling.clone()] {
                assert!(
                    copy_regular_file_missing(&from, &dest).is_err(),
                    "non-regular dest {} must error",
                    dest.display()
                );
            }
            assert!(
                std::fs::symlink_metadata(&dangling)
                    .expect("dangling link preserved")
                    .file_type()
                    .is_symlink(),
                "dangling symlink never written through"
            );
            // A symlink to a regular file is a migrated dest.
            let target = dir.path().join("target.toml");
            std::fs::write(&target, b"new").expect("write target");
            let link = dir.path().join("linked.toml");
            std::os::unix::fs::symlink(&target, &link)
                .expect("symlink to file");
            assert!(!copy_regular_file_missing(&from, &link).expect("skip"));
            assert_eq!(std::fs::read(&target).expect("read target"), b"new");
        }
    }

    #[test]
    fn migrate_legacy_dir_pair_nonregular_dest_blocks_marker_until_removed() {
        let root = tempfile::tempdir().expect("tempdir");
        let old_dir = root.path().join("etlp");
        let new_dir = root.path().join("kiseki");
        std::fs::create_dir_all(&old_dir).expect("mkdir old");
        std::fs::create_dir_all(new_dir.join("config.toml"))
            .expect("mkdir dest config");
        std::fs::write(old_dir.join("config.toml"), b"old")
            .expect("write config");

        migrate_legacy_dir_pair(&old_dir, &new_dir);
        assert!(
            !new_dir.join(MIGRATED_FROM_ETLP_MARKER).exists(),
            "marker must not seal an unmigrated config"
        );

        std::fs::remove_dir(new_dir.join("config.toml"))
            .expect("remove obstruction");
        migrate_legacy_dir_pair(&old_dir, &new_dir);
        assert_eq!(
            std::fs::read(new_dir.join("config.toml")).expect("read config"),
            b"old"
        );
        assert!(new_dir.join(MIGRATED_FROM_ETLP_MARKER).is_file());
    }

    #[cfg(unix)]
    #[test]
    fn migrate_legacy_dir_pair_copies_symlinked_config_and_seals() {
        // Dotfiles shape: legacy `config.toml` is a symlink into
        // a synced repo. It must be copied through (content, as
        // a regular file) before the marker seals — skipping it
        // silently lost the user's settings (incl. a custom
        // Trakt Client ID) to a fresh default config.
        let root = tempfile::tempdir().expect("tempdir");
        let old_dir = root.path().join("etlp");
        let new_dir = root.path().join("kiseki");
        let dotfiles = root.path().join("dotfiles");
        std::fs::create_dir_all(&old_dir).expect("mkdir old");
        std::fs::create_dir_all(&dotfiles).expect("mkdir dotfiles");
        std::fs::write(
            dotfiles.join("config.toml"),
            b"[trakt]\nclient_id = \"my-id\"\n",
        )
        .expect("write dotfiles config");
        std::os::unix::fs::symlink(
            dotfiles.join("config.toml"),
            old_dir.join("config.toml"),
        )
        .expect("symlink config");
        std::fs::write(old_dir.join("device_id"), b"dev-123")
            .expect("write device_id");

        migrate_legacy_dir_pair(&old_dir, &new_dir);

        let copied = new_dir.join("config.toml");
        assert!(
            !std::fs::symlink_metadata(&copied)
                .expect("copied config metadata")
                .file_type()
                .is_symlink(),
            "migrated config is a regular file, not a link"
        );
        assert_eq!(
            std::fs::read(&copied).expect("read config"),
            b"[trakt]\nclient_id = \"my-id\"\n"
        );
        assert_eq!(
            std::fs::read(new_dir.join("device_id")).expect("read id"),
            b"dev-123"
        );
        assert!(new_dir.join(MIGRATED_FROM_ETLP_MARKER).is_file());
    }

    #[cfg(unix)]
    #[test]
    fn migrate_legacy_dir_pair_unmigratable_symlink_blocks_marker() {
        // A symlink to a directory / FIFO / dangling target is
        // not migrated: the marker must stay unwritten so a
        // later launch retries, while regular siblings still
        // copy. Fixing the link then completes the migration.
        for shape in ["dir", "fifo", "dangling"] {
            let root = tempfile::tempdir().expect("tempdir");
            let old_dir = root.path().join("etlp");
            let new_dir = root.path().join("kiseki");
            std::fs::create_dir_all(&old_dir).expect("mkdir old");
            std::fs::write(old_dir.join("device_id"), b"dev-123")
                .expect("write device_id");
            let link = old_dir.join("config.toml");
            match shape {
                "dir" => {
                    let target = root.path().join("elsewhere");
                    std::fs::create_dir_all(&target).expect("mkdir target");
                    std::os::unix::fs::symlink(&target, &link)
                        .expect("symlink to dir");
                }
                "fifo" => {
                    let target = root.path().join("pipe");
                    let status = std::process::Command::new("mkfifo")
                        .arg(&target)
                        .status()
                        .expect("run mkfifo");
                    assert!(status.success(), "mkfifo {}", target.display());
                    std::os::unix::fs::symlink(&target, &link)
                        .expect("symlink to FIFO");
                }
                _ => {
                    std::os::unix::fs::symlink(
                        root.path().join("absent.toml"),
                        &link,
                    )
                    .expect("dangling symlink");
                }
            }

            // Thread + timeout: the FIFO shape must error fast,
            // never block startup on open.
            let (tx, rx) = std::sync::mpsc::channel();
            let (old, new) = (old_dir.clone(), new_dir.clone());
            std::thread::spawn(move || {
                migrate_legacy_dir_pair(&old, &new);
                let _ = tx.send(());
            });
            rx.recv_timeout(std::time::Duration::from_secs(5))
                .expect("migration blocked (FIFO regression?)");
            assert!(
                !new_dir.join(MIGRATED_FROM_ETLP_MARKER).exists(),
                "{shape} symlink must not seal the marker"
            );
            assert!(
                !new_dir.join("config.toml").exists(),
                "{shape} symlink must not materialize a config"
            );
            assert_eq!(
                std::fs::read(new_dir.join("device_id")).expect("read id"),
                b"dev-123",
                "{shape}: regular siblings still migrate"
            );

            // Replace the link with a regular file: the retry
            // completes and seals.
            std::fs::remove_file(&link).expect("remove link");
            std::fs::write(&link, b"player = \"mpv\"\n").expect("write config");
            migrate_legacy_dir_pair(&old_dir, &new_dir);
            assert_eq!(
                std::fs::read(new_dir.join("config.toml"))
                    .expect("read config"),
                b"player = \"mpv\"\n",
                "{shape}: retry migrates the fixed config"
            );
            assert!(
                new_dir.join(MIGRATED_FROM_ETLP_MARKER).is_file(),
                "{shape}: retry seals the marker"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn migrate_legacy_dir_pair_direct_fifo_blocks_marker() {
        // Same closure without the symlink: a direct FIFO entry
        // is not migrated and must not be sealed over.
        let root = tempfile::tempdir().expect("tempdir");
        let old_dir = root.path().join("etlp");
        let new_dir = root.path().join("kiseki");
        std::fs::create_dir_all(&old_dir).expect("mkdir old");
        let fifo = old_dir.join("config.toml");
        let status = std::process::Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .expect("run mkfifo");
        assert!(status.success(), "mkfifo {}", fifo.display());

        let (tx, rx) = std::sync::mpsc::channel();
        let (old, new) = (old_dir.clone(), new_dir.clone());
        std::thread::spawn(move || {
            migrate_legacy_dir_pair(&old, &new);
            let _ = tx.send(());
        });
        rx.recv_timeout(std::time::Duration::from_secs(5))
            .expect("migration blocked (FIFO regression?)");
        assert!(!new_dir.join(MIGRATED_FROM_ETLP_MARKER).exists());
        assert!(!new_dir.join("config.toml").exists());
    }

    #[test]
    fn remove_partial_destination_removes_readonly_file() {
        // Windows refuses to delete read-only files; the
        // cleanup clears the flag through the handle first.
        // (Unix deletion ignores the flag, so there this only
        // pins the helper contract — Windows CI discriminates.)
        let dir = tempfile::tempdir().expect("tempdir");
        let to = dir.path().join("partial.toml");
        let dest = std::fs::File::create(&to).expect("create partial");
        let mut permissions =
            dest.metadata().expect("partial metadata").permissions();
        permissions.set_readonly(true);
        dest.set_permissions(permissions.clone())
            .expect("make readonly");
        remove_partial_destination(dest, &to, &permissions);
        assert!(!to.exists(), "read-only partial destination removed");
    }
}

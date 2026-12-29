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
    match std::fs::File::create(&probe) {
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
    if all_ok && let Err(e) = std::fs::write(&marker, b"1") {
        eprintln!(
            "[kiseki] legacy migration marker write failed: path={} error={e}",
            marker.display()
        );
    }
}

/// Recursively copy regular files and directories from `src` to `dst` without
/// overwriting any existing entries in `dst` or following symlinks.
/// Returns `true` when every entry was copied (or already existed) cleanly.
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
        if ft.is_symlink() {
            continue;
        }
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
        } else if ft.is_file() {
            if to.exists() {
                continue;
            }
            if let Err(e) = std::fs::copy(&from, &to) {
                eprintln!(
                    "[kiseki] legacy migration copy failed: from={} to={} error={e}",
                    from.display(),
                    to.display()
                );
                all_ok = false;
            }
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
    if std::fs::copy(from, to).is_ok() {
        let _ = std::fs::remove_file(from);
    }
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
}

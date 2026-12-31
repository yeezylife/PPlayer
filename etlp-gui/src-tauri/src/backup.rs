//! Config backup, restore and reset.
//!
//! A backup is a `.zip` archive (named after the local time it was taken)
//! containing the single `config.toml`. Archives live under the data dir's
//! `backup/` folder; only the most recent [`MAX_BACKUPS`] are retained.

use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};

use etlp_server::platform;

/// Maximum number of backup archives kept on disk; older ones are pruned.
pub const MAX_BACKUPS: usize = 5;

/// Name of the single file stored inside each backup archive.
const CONFIG_ENTRY: &str = "config.toml";

/// Restore bounds. A legitimate backup is one `config.toml` (the
/// bundled template is ~9 KiB; even a config with hundreds of
/// servers/mappings stays far below these caps), so anything past
/// them is a corrupt or hostile archive — e.g. a zip bomb whose
/// tiny compressed payload expands to gigabytes in memory. The
/// caps are checked on the declared sizes first (no decompression
/// happens for an over-cap entry) and again on the bytes actually
/// read, in case a header understates its entry.
const MAX_BACKUP_ARCHIVE_BYTES: u64 = 32 * 1024 * 1024;
const MAX_BACKUP_ENTRIES: usize = 64;
const MAX_BACKUP_CONFIG_BYTES: u64 = 8 * 1024 * 1024;
const MAX_BACKUP_TOTAL_BYTES: u64 = 16 * 1024 * 1024;

/// One backup archive surfaced to the frontend.
#[derive(Debug, Clone, serde::Serialize)]
pub struct BackupEntry {
    /// Archive file name, e.g. `kiseki-backup-2026-06-20_15-30-45.zip`.
    pub name: String,
    /// Absolute path to the archive.
    pub path: String,
    /// Archive size in bytes.
    pub size: u64,
    /// Last-modified time in milliseconds since the Unix epoch.
    pub created_ms: u64,
}

/// Resolve the `backup/` directory, creating it if necessary.
fn backup_dir() -> Result<PathBuf, String> {
    let dir = platform::backup_dir()
        .ok_or_else(|| "cannot determine data directory".to_owned())?;
    match std::fs::create_dir_all(&dir) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
            // Let elevated copy create the parent for backup writes. Read-only
            // listing still falls back to an empty list in list_backups().
        }
        Err(e) => return Err(format!("create backup dir: {e}")),
    }
    Ok(dir)
}

/// Resolve the config directory.
fn config_dir() -> Result<PathBuf, String> {
    platform::config_dir()
        .ok_or_else(|| "cannot determine config directory".to_owned())
}

/// Resolve the active `config.toml` path for writing. (Reads must
/// presence-check first instead: this fallback cannot distinguish
/// a missing config from a present-but-invalid one — see
/// [`create_backup`].)
fn config_path() -> Result<PathBuf, String> {
    let dir = config_dir()?;
    Ok(etlp_config::existing_config_path(&dir)
        .unwrap_or_else(|| dir.join("config.toml")))
}

/// File's last-modified time in milliseconds since the Unix epoch (0 on error).
fn modified_ms(meta: &std::fs::Metadata) -> u64 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// List existing backups, newest first.
pub fn list_backups() -> Result<Vec<BackupEntry>, String> {
    let dir = backup_dir()?;
    let mut out: Vec<BackupEntry> = Vec::new();
    let entries = match std::fs::read_dir(&dir) {
        Ok(e) => e,
        Err(_) => return Ok(out),
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let is_zip = path
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.eq_ignore_ascii_case("zip"))
            .unwrap_or(false);
        if !is_zip {
            continue;
        }
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        out.push(BackupEntry {
            name: entry.file_name().to_string_lossy().into_owned(),
            path: path.to_string_lossy().into_owned(),
            size: meta.len(),
            created_ms: modified_ms(&meta),
        });
    }
    out.sort_by_key(|a| std::cmp::Reverse(a.created_ms));
    Ok(out)
}

/// Remove the oldest archives until at most [`MAX_BACKUPS`] remain.
fn prune(dir: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut zips: Vec<(PathBuf, u64)> = entries
        .flatten()
        .filter_map(|e| {
            let path = e.path();
            let is_zip = path
                .extension()
                .and_then(|x| x.to_str())
                .map(|x| x.eq_ignore_ascii_case("zip"))
                .unwrap_or(false);
            if !is_zip {
                return None;
            }
            let ms = e.metadata().map(|m| modified_ms(&m)).unwrap_or(0);
            Some((path, ms))
        })
        .collect();
    if zips.len() <= MAX_BACKUPS {
        return;
    }
    // Oldest first, then drop the leading surplus.
    zips.sort_by_key(|a| a.1);
    for (path, _) in zips.iter().take(zips.len() - MAX_BACKUPS) {
        let _ = std::fs::remove_file(path);
    }
}

/// Back up the current config, returning the freshly created entry.
///
/// The archive is named after the local time and contains `config.toml`. A
/// missing config must be materialized by the caller (`commands::backup_config`)
/// through the stateful helper first, so sentinel recording and effective
/// Trakt Client ID sync (including cancelling an active device-auth poll) are
/// never bypassed. Old archives beyond [`MAX_BACKUPS`] are pruned afterwards.
///
/// The config is archived as raw bytes: non-UTF-8 / corrupt files must be
/// backed up verbatim and never overwritten by the default template.
pub fn create_backup() -> Result<BackupEntry, String> {
    // Presence-check first (non-regular-file closure): the old
    // `existing_config_path` fallback conflated missing with
    // invalid, and the bare read then opened whatever occupied
    // the path — a FIFO at `config.toml` blocked forever while
    // the caller held the config lock. Missing/invalid error
    // without any read; only a present regular file is archived.
    let cfg = match etlp_config::config_presence(&config_dir()?) {
        etlp_config::ConfigPresence::Present(path) => path,
        etlp_config::ConfigPresence::Missing => {
            return Err("read config: no config file found".to_owned());
        }
        etlp_config::ConfigPresence::Invalid { path, source } => {
            return Err(format!("read config {}: {source}", path.display()));
        }
    };
    let content = read_backup_bytes(&cfg)?;
    let dir = backup_dir()?;
    write_backup_archive(&dir, &content)
}

/// Read the config bytes for backup without ever creating or modifying the
/// file; a missing or unreadable config is returned as an error.
///
/// The read itself is regular-file-only (non-blocking open +
/// `fstat`, see `etlp_core::open_regular_file`), so even a path
/// swapped to a FIFO after the caller's presence check errors
/// instead of blocking under the config lock.
fn read_backup_bytes(cfg: &Path) -> Result<Vec<u8>, String> {
    etlp_core::read_regular_file(cfg).map_err(|e| format!("read config: {e}"))
}

/// Testable core of [`create_backup`] operating on explicit config/backup
/// directories (the backup dir must already exist).
#[cfg(test)]
fn create_backup_at(cfg: &Path, dir: &Path) -> Result<BackupEntry, String> {
    let content = read_backup_bytes(cfg)?;
    write_backup_archive(dir, &content)
}

fn write_backup_archive(
    dir: &Path,
    content: &[u8],
) -> Result<BackupEntry, String> {
    let stamp = chrono::Local::now().format("%Y-%m-%d_%H-%M-%S").to_string();
    write_backup_archive_stamped(dir, content, &stamp)
}

/// [`write_backup_archive`] with the timestamp taken by the caller,
/// so tests can stage a name collision deterministically.
///
/// Names are claimed with `create_new`, never by an `exists()`
/// pre-check: `exists()` follows symlinks, so a dangling symlink
/// pre-placed at the predictable timestamp name looked "free" and
/// the old `File::create` then wrote the archive through the link
/// onto its target. A claimed name (real file or symlink, dangling
/// or not) is skipped for the next suffix instead.
fn write_backup_archive_stamped(
    dir: &Path,
    content: &[u8],
    stamp: &str,
) -> Result<BackupEntry, String> {
    // Disambiguate sub-second repeats so two quick backups never collide.
    for n in 1..=1000_u32 {
        let name = if n == 1 {
            format!("kiseki-backup-{stamp}.zip")
        } else {
            format!("kiseki-backup-{stamp}_{n}.zip")
        };
        let path = dir.join(&name);
        match write_zip_with_elevation(&path, content) {
            Ok(()) => {
                prune(dir);
                let meta = std::fs::metadata(&path)
                    .map_err(|e| format!("stat backup: {e}"))?;
                return Ok(BackupEntry {
                    name,
                    path: path.to_string_lossy().into_owned(),
                    size: meta.len(),
                    created_ms: modified_ms(&meta),
                });
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                continue;
            }
            Err(e) => return Err(format!("create backup archive: {e}")),
        }
    }
    Err("create backup archive: too many existing backups with          the same timestamp"
        .to_owned())
}

/// Write `content` as the [`CONFIG_ENTRY`] zip entry into `writer`.
fn write_zip_writer<W: std::io::Write + std::io::Seek>(
    writer: W,
    content: &[u8],
) -> std::io::Result<()> {
    let mut zip = zip::ZipWriter::new(writer);
    let opts: zip::write::SimpleFileOptions =
        zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated);
    zip.start_file(CONFIG_ENTRY, opts)
        .map_err(|e| std::io::Error::other(format!("zip entry: {e}")))?;
    zip.write_all(content)
        .map_err(|e| std::io::Error::other(format!("zip write: {e}")))?;
    zip.finish()
        .map_err(|e| std::io::Error::other(format!("zip finish: {e}")))?;
    Ok(())
}

/// Create a new zip at `path` holding `content` under [`CONFIG_ENTRY`].
///
/// `create_new` refuses any pre-existing entry — including a
/// pre-placed symlink, whose target the old truncating
/// `File::create` would have overwritten. A failed write removes
/// the partial archive this call created, so a corrupt zip is
/// never left listed as a backup. On Unix the archive is created
/// owner-only (`0o600`): it holds the full `config.toml`, tokens
/// included, so it must not inherit the umask default (typically
/// world-readable `0o644`) — matching the seeded-config and
/// token-temp writers.
fn write_zip(path: &Path, content: &[u8]) -> std::io::Result<()> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    let mut file =
        etlp_core::open_regular_file_with_options(path, &mut options)?;
    let result =
        write_zip_writer(&mut file, content).and_then(|()| file.sync_all());
    if result.is_err() {
        drop(file);
        let _ = std::fs::remove_file(path);
    }
    result
}

fn write_zip_with_elevation(
    path: &Path,
    content: &[u8],
) -> std::io::Result<()> {
    match write_zip(path, content) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
            // Never elevated-copy onto an existing entry: the
            // elevated `Copy-Item -Force` follows a symlink at the
            // destination and would overwrite its target with
            // admin rights. An existing entry (symlink included,
            // dangling or not) is a name collision; the caller
            // retries with the next suffix. (The check-to-copy
            // window cannot be closed with the elevated copy
            // primitive; it needs write access to the protected
            // backup dir, which is what elevation exists for.)
            match std::fs::symlink_metadata(path) {
                Ok(_) => {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::AlreadyExists,
                        "backup path already exists",
                    ));
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(e),
            }
            // Stage in an unpredictable O_EXCL temp file, written
            // through its own handle: a symlink pre-placed at a
            // guessed temp name cannot redirect the write.
            let mut tmp = tempfile::Builder::new()
                .prefix("kiseki-backup-")
                .suffix(".zip")
                .tempfile()?;
            write_zip_writer(tmp.as_file_mut(), content)?;
            tmp.as_file().sync_all()?;
            let tmp = tmp.into_temp_path();
            crate::elevated_fs::copy_file(&tmp, path).map_err(|e| {
                std::io::Error::other(format!("create zip with elevation: {e}"))
            })
        }
        Err(e) => Err(e),
    }
}

/// Bounds for [`read_zip_capped`]; production uses the `MAX_BACKUP_*`
/// constants, tests shrink them so over-cap archives stay tiny.
#[derive(Clone, Copy)]
struct BackupCaps {
    archive_bytes: u64,
    entries: usize,
    config_bytes: u64,
    total_bytes: u64,
}

/// Read the `config.toml` payload from a backup zip at `path`,
/// bounded so a hostile archive cannot expand without limit in
/// memory. Nothing is extracted to disk, so entry names are
/// validated (no traversal, no symlinks) purely as defense in
/// depth. (Duplicate entry names collapse in the zip reader's
/// central-directory map, so `by_name` is unambiguous.)
fn read_zip(path: &Path) -> Result<String, String> {
    read_zip_capped(
        path,
        BackupCaps {
            archive_bytes: MAX_BACKUP_ARCHIVE_BYTES,
            entries: MAX_BACKUP_ENTRIES,
            config_bytes: MAX_BACKUP_CONFIG_BYTES,
            total_bytes: MAX_BACKUP_TOTAL_BYTES,
        },
    )
}

fn read_zip_capped(path: &Path, caps: BackupCaps) -> Result<String, String> {
    // Open first, then `fstat` the handle (non-regular-file
    // closure): a bare `File::open` on a FIFO named `*.zip`
    // blocks until a writer appears — restore holds the config
    // lock across this read, so that deadlocks every config
    // operation — and a metadata-then-open sequence both races
    // a swap to a FIFO and lets the archive-size cap be checked
    // against a different file than the one read. The
    // non-blocking regular-file open rejects non-regular shapes
    // without reading them, and the cap is measured on the very
    // handle the archive is parsed from.
    let file = etlp_core::open_regular_file(path)
        .map_err(|e| format!("open zip: {e}"))?;
    let meta = file.metadata().map_err(|e| format!("open zip: {e}"))?;
    if meta.len() > caps.archive_bytes {
        return Err(format!(
            "backup archive is too large ({} bytes, limit {})",
            meta.len(),
            caps.archive_bytes
        ));
    }
    let mut archive =
        zip::ZipArchive::new(file).map_err(|e| format!("read zip: {e}"))?;
    if archive.len() > caps.entries {
        return Err(format!(
            "backup archive has too many entries ({}, limit {})",
            archive.len(),
            caps.entries
        ));
    }
    let mut total: u64 = 0;
    let mut has_config = false;
    for i in 0..archive.len() {
        let entry = archive
            .by_index(i)
            .map_err(|e| format!("read zip entry: {e}"))?;
        if entry.enclosed_name().is_none() || entry.name().contains('\\') {
            return Err(format!(
                "backup archive has an unsafe entry name: {}",
                entry.name()
            ));
        }
        if entry.is_symlink() {
            return Err(format!(
                "backup archive has a symlink entry: {}",
                entry.name()
            ));
        }
        if entry.name() == CONFIG_ENTRY {
            has_config = true;
            if entry.size() > caps.config_bytes {
                return Err(format!(
                    "backup config entry is too large ({} bytes, limit {})",
                    entry.size(),
                    caps.config_bytes
                ));
            }
        }
        total = total
            .checked_add(entry.size())
            .filter(|t| *t <= caps.total_bytes)
            .ok_or_else(|| {
                format!(
                    "backup archive expands to more than {} bytes",
                    caps.total_bytes
                )
            })?;
    }
    if !has_config {
        return Err(format!("backup is missing {CONFIG_ENTRY}"));
    }
    let mut entry = archive
        .by_name(CONFIG_ENTRY)
        .map_err(|_| format!("backup is missing {CONFIG_ENTRY}"))?;
    // Read at most cap+1 bytes even if the header understated the
    // entry: the extra byte proves overflow without ever holding
    // the unbounded expansion.
    let mut bytes = Vec::new();
    entry
        .by_ref()
        .take(caps.config_bytes.saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(|e| format!("extract config: {e}"))?;
    if bytes.len() as u64 > caps.config_bytes {
        return Err(format!(
            "backup config entry is too large (limit {} bytes)",
            caps.config_bytes
        ));
    }
    String::from_utf8(bytes)
        .map_err(|e| format!("extract config: not valid UTF-8: {e}"))
}

/// Validate a backup's config payload as a full Config (not just TOML
/// syntax), so a type/enum-invalid backup is rejected before it can
/// overwrite the live config and only fail the subsequent reload.
fn validate_backup_config(body: &str) -> Result<etlp_config::Config, String> {
    etlp_config::Config::parse_toml(body, Path::new(CONFIG_ENTRY))
        .map_err(|e| format!("backup config is invalid, not restored: {e}"))
}

/// Read and validate a backup archive without writing anything,
/// returning the config body and its parsed form. Restore gates
/// a legacy Trakt token for the restored Client ID between this
/// read and [`write_restored_config`], so the gate is recorded
/// before the new config lands.
pub fn read_validated_backup(
    path: &str,
) -> Result<(String, etlp_config::Config), String> {
    let content = read_zip(Path::new(path))?;
    // Strip a BOM (Windows backups carry one) before validating.
    let body = content
        .strip_prefix('\u{feff}')
        .unwrap_or(&content)
        .to_owned();
    let config = validate_backup_config(&body)?;
    Ok((body, config))
}

/// Publish a previously validated backup body as the live config.
pub fn write_restored_config(body: &str) -> Result<(), String> {
    let cfg = config_path()?;
    match etlp_config::write_config_str(&cfg, body) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
            // Unpredictable O_EXCL staging file: a symlink
            // pre-placed at the old pid-derived name would have
            // redirected the restored config write onto its target.
            let tmp = crate::elevated_fs::stage_temp_config(
                "kiseki-restore-config-",
                body,
            )
            .map_err(|e| format!("write temp config: {e}"))?;
            crate::elevated_fs::copy_file(&tmp, &cfg)
                .map_err(|e| format!("write config with elevation: {e}"))
        }
        Err(e) => Err(format!("write config: {e}")),
    }
}

/// Delete a backup archive at `path`.
pub fn delete_backup(path: &str) -> Result<(), String> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
            crate::elevated_fs::remove_file(Path::new(path))
                .map_err(|e| format!("delete backup with elevation: {e}"))
        }
        Err(e) => Err(format!("delete backup: {e}")),
    }
}

/// Reset the live config to `template` (the bundled default, or
/// the user's Downloads template — resolved and parsed by the
/// caller so a legacy Trakt token can be gated for its Client ID
/// before the write, and the exact gated template is the one
/// published). `intent` is likewise fixed by the caller at its
/// existence check, before the template read and the gate: it is
/// forwarded verbatim, never re-measured here, so a config that
/// appeared in between a missing check is adopted with the
/// unknown-baseline sentinel instead of overwritten by defaults.
pub fn reset_config(
    template: &str,
    intent: crate::commands::DefaultConfigIntent,
) -> Result<(), String> {
    let cfg = config_path()?;
    reset_config_at(&cfg, template, intent)
}

/// Testable core of [`reset_config`] operating on an explicit
/// config path.
fn reset_config_at(
    cfg: &Path,
    template: &str,
    intent: crate::commands::DefaultConfigIntent,
) -> Result<(), String> {
    crate::commands::write_default_config_with_template(cfg, template, intent)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zip_roundtrips_config() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("backup.zip");
        let body = "[emby]\nplayer = \"mpv\"\n";
        write_zip(&path, body.as_bytes()).expect("write zip");
        assert!(path.is_file());
        let read = read_zip(&path).expect("read zip");
        assert_eq!(read, body);
    }

    #[test]
    fn create_backup_archives_non_utf8_config_without_overwriting() {
        let cfg_dir = tempfile::tempdir().expect("cfg dir");
        let backup_dir = tempfile::tempdir().expect("backup dir");
        let cfg = cfg_dir.path().join("config.toml");
        let raw = b"[emby]\nplayer = \"mpv\"\n# \xff\xfe\x80\n";
        std::fs::write(&cfg, raw).expect("write raw config");

        let entry = create_backup_at(&cfg, backup_dir.path())
            .expect("backup non-UTF-8 config");
        assert_eq!(
            std::fs::read(&cfg).expect("read original"),
            raw,
            "backup must not overwrite the original config"
        );
        let file = std::fs::File::open(&entry.path).expect("open zip");
        let mut archive = zip::ZipArchive::new(file).expect("zip archive");
        let mut archived = Vec::new();
        archive
            .by_name(CONFIG_ENTRY)
            .expect("config entry")
            .read_to_end(&mut archived)
            .expect("read archived bytes");
        assert_eq!(archived, raw);
        assert!(
            read_zip(Path::new(&entry.path)).is_err(),
            "non-UTF-8 backup must not pass TOML restore validation"
        );
    }

    #[test]
    fn create_backup_read_error_does_not_touch_config_or_backup_dir() {
        let cfg_dir = tempfile::tempdir().expect("cfg dir");
        let backup_dir = tempfile::tempdir().expect("backup dir");
        let err = create_backup_at(cfg_dir.path(), backup_dir.path())
            .expect_err("directory path is not a readable config file");
        assert!(!err.is_empty());
        assert!(cfg_dir.path().is_dir());
        assert_eq!(
            std::fs::read_dir(cfg_dir.path())
                .expect("read cfg dir")
                .count(),
            0,
            "unreadable config must not be replaced with a default"
        );
        assert_eq!(
            std::fs::read_dir(backup_dir.path())
                .expect("read backup dir")
                .count(),
            0,
            "failed read must not write an archive"
        );
    }

    #[test]
    fn create_backup_missing_config_fails_without_creating_file() {
        let cfg_dir = tempfile::tempdir().expect("cfg dir");
        let backup_dir = tempfile::tempdir().expect("backup dir");
        let cfg = cfg_dir.path().join("config.toml");
        let err = create_backup_at(&cfg, backup_dir.path())
            .expect_err("missing config must not be silently materialized");
        assert!(!err.is_empty());
        assert!(
            !cfg.exists(),
            "archiver must not write a default config on its own"
        );
        assert_eq!(
            std::fs::read_dir(backup_dir.path())
                .expect("read backup dir")
                .count(),
            0
        );
    }

    /// Run `f` on a thread and fail (rather than hang the suite)
    /// if it does not finish promptly: a regression to a bare
    /// blocking read of a FIFO must surface as a test failure,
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
            .expect("operation blocked (FIFO read regression?)")
    }

    #[cfg(unix)]
    fn make_fifo(path: &Path) {
        let status = std::process::Command::new("mkfifo")
            .arg(path)
            .status()
            .expect("run mkfifo");
        assert!(status.success(), "mkfifo {}", path.display());
    }

    #[cfg(unix)]
    #[test]
    fn fifo_config_backup_and_zip_restore_error_without_blocking() {
        // Backup read: a FIFO at the config path errors promptly
        // (it previously blocked forever under the config lock)
        // and no archive is written.
        let cfg_dir = tempfile::tempdir().expect("cfg dir");
        let backup_dir = tempfile::tempdir().expect("backup dir");
        let cfg = cfg_dir.path().join("config.toml");
        make_fifo(&cfg);
        let cfg_path = cfg.clone();
        let backup_path = backup_dir.path().to_path_buf();
        let err =
            without_hanging(move || create_backup_at(&cfg_path, &backup_path))
                .expect_err("FIFO config must not be backed up");
        assert!(
            err.contains("not a regular file"),
            "unexpected error: {err}"
        );
        assert_eq!(
            std::fs::read_dir(backup_dir.path())
                .expect("read backup dir")
                .count(),
            0,
            "failed FIFO backup must not write an archive"
        );

        // Restore read: a FIFO named like a backup zip errors
        // promptly instead of blocking the open under the lock.
        let dir = tempfile::tempdir().expect("tempdir");
        let fifo_zip = dir.path().join("kiseki-backup-fifo.zip");
        make_fifo(&fifo_zip);
        let fifo_path = fifo_zip.clone();
        let err = without_hanging(move || read_zip(&fifo_path))
            .expect_err("FIFO zip must not be restored");
        assert!(
            err.contains("not a regular file"),
            "unexpected error: {err}"
        );

        // A symlink to a FIFO zip is the same shape through the
        // link; a symlink to a regular zip still restores.
        let link = dir.path().join("link.zip");
        std::os::unix::fs::symlink(&fifo_zip, &link)
            .expect("symlink to FIFO zip");
        let link_path = link.clone();
        let err = without_hanging(move || read_zip(&link_path))
            .expect_err("symlink-to-FIFO zip must error");
        assert!(
            err.contains("not a regular file"),
            "unexpected error: {err}"
        );

        let real = dir.path().join("real.zip");
        write_zip(&real, b"[emby]\n").expect("write real zip");
        let real_link = dir.path().join("real-link.zip");
        std::os::unix::fs::symlink(&real, &real_link)
            .expect("symlink to real zip");
        assert_eq!(
            read_zip(&real_link).expect("read through link"),
            "[emby]\n"
        );
    }

    #[test]
    fn read_zip_rejects_directory_without_reading_it() {
        let dir = tempfile::tempdir().expect("tempdir");
        let err = read_zip(dir.path())
            .expect_err("directory is not a backup archive");
        // Unix opens the directory and the `fstat` check rejects
        // it; Windows refuses the open itself. Either way it
        // errors without being read as an archive.
        #[cfg(unix)]
        assert!(
            err.contains("not a regular file"),
            "unexpected error: {err}"
        );
        #[cfg(not(unix))]
        assert!(!err.is_empty(), "directory zip must error");
    }

    #[test]
    fn reset_forwards_caller_intent_without_remeasuring_existence() {
        // Reset captured "missing" at its existence check, then a
        // config appeared during the template read / token gate:
        // forwarding the materializing intent adopts the appeared
        // file byte-identical and records the unknown-baseline
        // sentinel, instead of re-measuring existence here and
        // overwriting it with defaults and no sentinel.
        let dir = tempfile::tempdir().expect("tempdir");
        let cfg = dir.path().join("config.toml");
        let appeared = "[trakt]\nclient_id = \"client-a\"\n";
        std::fs::write(&cfg, appeared).expect("write appeared config");
        reset_config_at(
            &cfg,
            "[server]\nlisten_port = 58000\n",
            crate::commands::DefaultConfigIntent::MaterializeMissing,
        )
        .expect("adopt appeared config");
        assert_eq!(
            std::fs::read_to_string(&cfg).expect("read adopted"),
            appeared,
            "just-appeared config must not be overwritten by reset defaults"
        );
        assert!(
            crate::commands::trakt_unknown_baseline_path(dir.path()).is_file(),
            "materializing reset must record the unknown-baseline sentinel"
        );

        // Resetting a config that existed at the caller's check
        // still overwrites it, and records no sentinel.
        let dir = tempfile::tempdir().expect("tempdir");
        let cfg = dir.path().join("config.toml");
        std::fs::write(&cfg, appeared).expect("write existing config");
        reset_config_at(
            &cfg,
            "[server]\nlisten_port = 58000\n",
            crate::commands::DefaultConfigIntent::OverwriteExisting,
        )
        .expect("reset overwrites existing config");
        let reset =
            etlp_config::Config::load_file(&cfg).expect("load reset config");
        assert!(reset.trakt.client_id.is_empty());
        assert!(
            !crate::commands::trakt_unknown_baseline_path(dir.path()).exists(),
            "overwriting reset must not record the unknown-baseline sentinel"
        );
    }

    #[test]
    fn read_zip_rejects_archive_without_config() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("empty.zip");
        let file = std::fs::File::create(&path).expect("create");
        let mut zip = zip::ZipWriter::new(file);
        zip.start_file("other.txt", zip::write::SimpleFileOptions::default())
            .expect("entry");
        zip.write_all(b"nope").expect("write");
        zip.finish().expect("finish");

        assert!(read_zip(&path).is_err());
    }

    #[test]
    fn validate_backup_config_rejects_invalid_config_not_just_toml() {
        assert!(
            validate_backup_config("[server]\nlisten_port = 58000\n").is_ok()
        );
        // Valid TOML, invalid Config (wrong type / unknown enum variant):
        // must be rejected before the live config is overwritten.
        for body in [
            "[server]\nlisten_port = \"abc\"\n",
            "[gui]\nsync_notify_mode = \"loud\"\n",
            "[server\n",
        ] {
            let err = validate_backup_config(body)
                .expect_err("invalid backup must be rejected");
            assert!(err.contains("not restored"), "unexpected error: {err}");
        }
    }

    #[test]
    fn list_and_read_support_legacy_etlp_and_kiseki_backup_prefixes() {
        let dir = tempfile::tempdir().expect("tempdir");
        let legacy = dir.path().join("etlp-backup-2026-01-01_12-00-00.zip");
        let current = dir.path().join("kiseki-backup-2026-06-20_15-30-45.zip");
        let legacy_body = "[emby]\nplayer = \"vlc\"\n";
        let current_body = "[emby]\nplayer = \"mpv\"\n";
        write_zip(&legacy, legacy_body.as_bytes()).expect("write legacy");
        write_zip(&current, current_body.as_bytes()).expect("write current");

        assert_eq!(read_zip(&legacy).expect("read legacy"), legacy_body);
        assert_eq!(read_zip(&current).expect("read current"), current_body);

        // Both archives share the `.zip` filter used by list_backups/prune.
        let mut names: Vec<String> = std::fs::read_dir(dir.path())
            .expect("read dir")
            .flatten()
            .filter(|e| {
                e.path()
                    .extension()
                    .and_then(|x| x.to_str())
                    .is_some_and(|x| x.eq_ignore_ascii_case("zip"))
            })
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        assert_eq!(
            names,
            vec![
                "etlp-backup-2026-01-01_12-00-00.zip".to_owned(),
                "kiseki-backup-2026-06-20_15-30-45.zip".to_owned(),
            ]
        );
    }
    fn write_entries_zip(path: &Path, entries: &[(&str, &[u8])]) {
        let file = std::fs::File::create(path).expect("create zip");
        let mut zip = zip::ZipWriter::new(file);
        for (name, body) in entries {
            zip.start_file(
                *name,
                zip::write::SimpleFileOptions::default()
                    .compression_method(zip::CompressionMethod::Deflated),
            )
            .expect("entry");
            zip.write_all(body).expect("write entry");
        }
        zip.finish().expect("finish zip");
    }

    fn small_caps() -> BackupCaps {
        BackupCaps {
            archive_bytes: 1024 * 1024,
            entries: 4,
            config_bytes: 64,
            total_bytes: 128,
        }
    }

    #[test]
    fn read_zip_rejects_oversized_config_entry() {
        // Highly compressible payload: the archive stays tiny
        // while the entry expands past the cap (zip bomb shape).
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("bomb.zip");
        let payload = vec![b'a'; 4096];
        write_entries_zip(&path, &[(CONFIG_ENTRY, &payload)]);
        assert!(
            std::fs::metadata(&path).expect("stat").len() < 1024,
            "fixture must be a small archive with a large entry"
        );
        let err = read_zip_capped(&path, small_caps())
            .expect_err("oversized config entry must be rejected");
        assert!(err.contains("too large"), "unexpected error: {err}");

        // The production cap rejects a >8 MiB config entry too.
        let big = vec![b'a'; (MAX_BACKUP_CONFIG_BYTES + 1) as usize];
        write_entries_zip(&path, &[(CONFIG_ENTRY, &big)]);
        let err = read_zip(&path).expect_err("production cap must reject");
        assert!(err.contains("too large"), "unexpected error: {err}");
    }

    #[test]
    fn read_zip_rejects_entry_count_total_and_traversal() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("backup.zip");
        let body: &[u8] = b"[emby]\nplayer = \"mpv\"\n";

        // Entry count cap.
        let many: Vec<(String, &[u8])> =
            (0..5).map(|i| (format!("extra-{i}.txt"), body)).collect();
        let mut entries: Vec<(&str, &[u8])> = vec![(CONFIG_ENTRY, body)];
        entries.extend(many.iter().map(|(n, b)| (n.as_str(), *b)));
        write_entries_zip(&path, &entries);
        let err =
            read_zip_capped(&path, small_caps()).expect_err("too many entries");
        assert!(err.contains("too many entries"), "unexpected: {err}");

        // Total expanded size cap, via a non-config entry.
        let filler = vec![b'x'; 200];
        write_entries_zip(
            &path,
            &[(CONFIG_ENTRY, body), ("filler.bin", &filler)],
        );
        let err = read_zip_capped(&path, small_caps())
            .expect_err("total expansion over cap");
        assert!(err.contains("expands to more"), "unexpected: {err}");

        // Traversal entry name, even beside a valid config.
        write_entries_zip(
            &path,
            &[(CONFIG_ENTRY, body), ("../evil.toml", body)],
        );
        let err =
            read_zip_capped(&path, small_caps()).expect_err("traversal entry");
        assert!(err.contains("unsafe entry name"), "unexpected: {err}");

        // Archive file size cap.
        write_entries_zip(&path, &[(CONFIG_ENTRY, body)]);
        let caps = BackupCaps {
            archive_bytes: 8,
            ..small_caps()
        };
        let err = read_zip_capped(&path, caps).expect_err("archive cap");
        assert!(err.contains("archive is too large"), "unexpected: {err}");

        // And the legitimate shape still round-trips under caps.
        assert_eq!(
            read_zip_capped(&path, small_caps()).expect("legit backup"),
            std::str::from_utf8(body).expect("utf8")
        );
    }

    #[cfg(unix)]
    #[test]
    fn write_zip_creates_owner_only_archive() {
        use std::os::unix::fs::PermissionsExt as _;

        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("backup.zip");
        write_zip(&path, b"[emby]\n").expect("write zip");
        let mode = std::fs::metadata(&path).expect("meta").permissions().mode()
            & 0o777;
        assert_eq!(
            mode, 0o600,
            "backup archive holds config tokens and must not be \
             group/world-readable"
        );
    }

    #[cfg(unix)]
    #[test]
    fn write_zip_refuses_preplaced_symlink_without_touching_target() {
        let dir = tempfile::tempdir().expect("tempdir");
        let victim = dir.path().join("victim.txt");
        std::fs::write(&victim, b"precious").expect("write victim");
        let path = dir.path().join("backup.zip");
        std::os::unix::fs::symlink(&victim, &path).expect("symlink");

        let err = write_zip(&path, b"[emby]\n")
            .expect_err("pre-placed symlink must be refused");
        assert_eq!(err.kind(), std::io::ErrorKind::AlreadyExists);
        assert_eq!(
            std::fs::read(&victim).expect("read victim"),
            b"precious",
            "symlink target must be untouched"
        );
        assert!(
            std::fs::symlink_metadata(&path)
                .expect("link metadata")
                .file_type()
                .is_symlink(),
            "the symlink itself must not be replaced"
        );

        // Dangling symlink: `exists()` says free, create_new must
        // still refuse and must not create the target.
        let missing = dir.path().join("not-created.txt");
        let dangling = dir.path().join("dangling.zip");
        std::os::unix::fs::symlink(&missing, &dangling).expect("symlink");
        assert!(!dangling.exists(), "dangling link looks free");
        let err = write_zip(&dangling, b"[emby]\n")
            .expect_err("dangling symlink must be refused");
        assert_eq!(err.kind(), std::io::ErrorKind::AlreadyExists);
        assert!(!missing.exists(), "target must not be created");
    }

    #[cfg(unix)]
    #[test]
    fn backup_archive_skips_preplaced_symlink_name() {
        let dir = tempfile::tempdir().expect("tempdir");
        let victim = dir.path().join("victim.txt");
        std::fs::write(&victim, b"precious").expect("write victim");
        let stamp = "2026-06-20_15-30-45";
        let claimed = dir.path().join(format!("kiseki-backup-{stamp}.zip"));
        std::os::unix::fs::symlink(&victim, &claimed).expect("symlink");

        let body = "[emby]\nplayer = \"mpv\"\n";
        let entry =
            write_backup_archive_stamped(dir.path(), body.as_bytes(), stamp)
                .expect("backup skips the claimed name");
        assert_eq!(entry.name, format!("kiseki-backup-{stamp}_2.zip"));
        assert_eq!(
            std::fs::read(&victim).expect("read victim"),
            b"precious",
            "symlink target must be untouched"
        );
        assert_eq!(
            read_zip(Path::new(&entry.path)).expect("read backup"),
            body,
            "legitimate backup still round-trips"
        );
    }
}

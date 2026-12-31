//! Persistent device identifier for the etlp client.
//!
//! On first run, a UUID v4 is generated and written to the platform cache
//! directory. Subsequent runs read the same UUID so the Emby/Jellyfin server
//! recognises the client across sessions.

use uuid::Uuid;

/// Load the persisted device ID from `path`, or generate and save a new one.
///
/// Creates parent directories if they do not exist. Returns an in-memory UUID
/// (not persisted) only when the file cannot be read or written.
pub fn load_or_create_at(path: &std::path::Path) -> String {
    // Regular-file read/write: a FIFO at this path must not
    // wedge startup in a blocking open — neither the read nor
    // the create-write that follows a failed read. It falls
    // back to an in-memory UUID, like any unreadable file.
    if let Ok(id) = etlp_core::read_regular_file_to_string(path) {
        let trimmed = id.trim();
        if !trimmed.is_empty() {
            return trimmed.to_owned();
        }
    }

    let id = Uuid::new_v4().to_string();
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let _ = etlp_core::write_regular_file(path, id.as_bytes());
    id
}

/// Load the persisted device ID from the platform data directory.
///
/// Falls back to a new in-memory UUID when the data directory cannot be
/// determined or the file cannot be written.
#[must_use]
pub fn load_or_create() -> String {
    match crate::platform::dirs::data_dir() {
        Some(dir) => load_or_create_at(&dir.join("device_id")),
        None => Uuid::new_v4().to_string(),
    }
}

#[cfg(test)]
mod tests {
    use tempfile::tempdir;

    use super::*;

    #[test]
    fn load_or_create_returns_valid_uuid() {
        let dir = tempdir().expect("tempdir");
        let path = dir.path().join("device_id");
        let id = load_or_create_at(&path);
        assert!(!id.is_empty());
        assert_eq!(id.len(), 36, "unexpected format: {id}");
    }

    #[test]
    fn load_or_create_is_stable() {
        let dir = tempdir().expect("tempdir");
        let path = dir.path().join("device_id");
        let a = load_or_create_at(&path);
        let b = load_or_create_at(&path);
        assert_eq!(a, b, "device_id must not change between calls");
    }

    /// Non-regular-file closure: a FIFO `device_id` falls back
    /// to an in-memory UUID promptly — neither the read nor the
    /// create-write after it may wedge startup in a blocking
    /// open. Thread + timeout so a regression fails instead of
    /// hanging the suite.
    #[cfg(unix)]
    #[test]
    fn load_or_create_fifo_falls_back_without_blocking() {
        use std::os::unix::fs::FileTypeExt as _;

        let dir = tempdir().expect("tempdir");
        let path = dir.path().join("device_id");
        let status = std::process::Command::new("mkfifo")
            .arg(&path)
            .status()
            .expect("run mkfifo");
        assert!(status.success(), "mkfifo {}", path.display());
        let thread_path = path.clone();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(load_or_create_at(&thread_path));
        });
        let id = rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("load_or_create_at blocked on FIFO (regression?)");
        assert_eq!(id.len(), 36, "unexpected format: {id}");
        // Nothing was persisted through the pipe: the FIFO is
        // untouched and a second call mints a fresh in-memory id.
        assert!(
            std::fs::metadata(&path)
                .expect("metadata")
                .file_type()
                .is_fifo(),
            "FIFO device_id must be left untouched"
        );
        assert_ne!(load_or_create_at(&path), id);
    }
}

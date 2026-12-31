//! HTTP range downloader with state persistence.
//!
//! [`Downloader`] fetches a URL in byte-range segments and writes them into a
//! local file, resuming from where it left off on restart. State is persisted
//! as a sidecar JSON file so a crashed or paused download can resume.
//!
//! Cancel and pause are driven by [`std::sync::atomic::AtomicBool`] flags so
//! they can be set from any task without needing a mutable borrow.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use serde::{Deserialize, Serialize};
use thiserror::Error;
use tracing::{error, info};

use crate::lock::{LockError, TaskFileLock};

// ── Error ─────────────────────────────────────────────────────────────────────

/// Errors from the downloader.
#[derive(Debug, Error)]
pub enum DownloadError {
    /// OS-level IO failure.
    #[error("IO: {0}")]
    Io(#[from] std::io::Error),
    /// HTTP error (connection, timeout, status).
    #[error("HTTP: {0}")]
    Http(#[from] reqwest::Error),
    /// JSON state (de)serialization failure.
    #[error("JSON: {0}")]
    Json(#[from] serde_json::Error),
    /// File-lock operation failed.
    #[error("lock: {0}")]
    Lock(#[from] LockError),
    /// Server did not return a `Content-Length` header.
    #[error("Content-Length missing from server response")]
    NoContentLength,
    /// Caller set the cancel flag mid-download.
    #[error("download cancelled")]
    Cancelled,
    /// Caller set the pause flag mid-download.
    #[error("download paused")]
    Paused,
}

// ── Serialised task state ─────────────────────────────────────────────────────

#[derive(Debug, Serialize, Deserialize)]
struct TaskState {
    id: String,
    stream_url: String,
    size: Option<u64>,
    progress: f64,
    download_only: bool,
    pause: bool,
}

// ── Downloader ────────────────────────────────────────────────────────────────

/// A single HTTP range downloader instance.
///
/// Construction attempts a non-blocking file lock; if another process holds
/// the lock the instance enters read-only mode (`has_lock == false`).
pub struct Downloader {
    /// Unique identifier — used as the data file name.
    pub id: String,
    /// Source URL.
    pub url: String,
    /// Destination file path.
    pub file: PathBuf,
    /// State / lock sidecar.
    pub file_lock: TaskFileLock,
    /// Set `true` to abort the next chunk write.
    pub cancel: Arc<AtomicBool>,
    /// Set `true` to pause (returns `Paused` error from range loop).
    pub pause: Arc<AtomicBool>,
    /// Total file size in bytes (filled on first HEAD request).
    pub size: Option<u64>,
    /// Download progress as a fraction 0.0–1.0.
    pub progress: f64,
    /// When `true`, do not trigger playback after download completes.
    pub download_only: bool,
    /// Shortcut: file exists and is not locked — already fully downloaded.
    pub is_done: bool,
    client: reqwest::Client,
}

/// Whether `path` names the platform null device, the
/// documented discard sink for prefetch-only downloads.
///
/// `NUL` is a device only on Windows; on Unix it is an ordinary
/// file name, and treating it as a sink would silently discard
/// a download the caller asked to keep.
#[cfg(windows)]
fn is_null_sink(path: &Path) -> bool {
    path == Path::new("/dev/null")
        || path
            .file_name()
            .is_some_and(|name| name.eq_ignore_ascii_case("NUL"))
}

#[cfg(not(windows))]
fn is_null_sink(path: &Path) -> bool {
    path == Path::new("/dev/null")
}

impl Downloader {
    /// Construct a downloader for `url` with the given `id`.
    ///
    /// If `save_path` is given, data is written there (e.g. `/dev/null` for
    /// prefetch-only). Otherwise data goes to `{cache_path}/{id}`.
    pub fn new(
        url: String,
        id: String,
        client: reqwest::Client,
        cache_path: &Path,
        save_path: Option<&Path>,
    ) -> Result<Self, DownloadError> {
        let file = save_path
            .map(PathBuf::from)
            .unwrap_or_else(|| cache_path.join(&id));
        let task_file = cache_path.join(format!("{id}.json"));
        let file_lock = TaskFileLock::new(&task_file);

        let is_done = file.exists() && !file_lock.lock_path.exists();

        let mut dl = Self {
            id,
            url,
            file,
            file_lock,
            cancel: Arc::new(AtomicBool::new(false)),
            pause: Arc::new(AtomicBool::new(false)),
            size: None,
            progress: 0.0,
            download_only: false,
            is_done,
            client,
        };

        if is_done {
            dl.restore_state();
        } else {
            let locked = dl.file_lock.try_lock()?;
            if locked {
                info!("dl: lock success: {}", dl.id);
                if !dl.restore_state() {
                    dl.save_state()?;
                }
            } else {
                info!(
                    "dl: lock failed: already locked by another process. {}",
                    dl.id
                );
                dl.restore_state();
            }
        }

        Ok(dl)
    }

    /// Persist current progress/state to the task JSON sidecar.
    pub fn save_state(&self) -> Result<(), DownloadError> {
        let state = TaskState {
            id: self.id.clone(),
            stream_url: self.url.clone(),
            size: self.size,
            progress: self.progress,
            download_only: self.download_only,
            pause: self.pause.load(Ordering::Relaxed),
        };
        let json = serde_json::to_string_pretty(&state)?;
        etlp_core::write_regular_file(
            self.file_lock.task_path.as_path(),
            json.as_bytes(),
        )?;
        Ok(())
    }

    /// Load state from the task JSON sidecar.
    ///
    /// Returns `true` if state was found and applied, `false` otherwise.
    pub fn restore_state(&mut self) -> bool {
        let Ok(content) = etlp_core::read_regular_file_to_string(
            self.file_lock.task_path.as_path(),
        ) else {
            return false;
        };
        let Ok(state): Result<TaskState, _> = serde_json::from_str(&content)
        else {
            return false;
        };
        self.progress = state.progress;
        self.download_only = state.download_only;
        self.size = state.size;
        if state.pause {
            self.pause.store(true, Ordering::Relaxed);
        }
        true
    }

    /// Mark the download as fully complete and release the lock.
    pub fn mark_done(&mut self) {
        self.is_done = true;
        self.file_lock.unlock();
        let _ = std::fs::remove_file(&self.file_lock.lock_path);
    }

    /// Fetch and cache the file size via a HEAD request.
    pub async fn get_size(&mut self) -> Result<u64, DownloadError> {
        if let Some(sz) = self.size {
            return Ok(sz);
        }
        let resp = self.client.head(&self.url).send().await?;
        let len = resp
            .headers()
            .get(reqwest::header::CONTENT_LENGTH)
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.parse::<u64>().ok())
            .ok_or(DownloadError::NoContentLength)?;
        self.size = Some(len);
        Ok(len)
    }

    /// Download the byte range `start..=end` into the file.
    ///
    /// Returns the byte offset reached. On success this equals `end`; a lower
    /// value indicates a partial write (retry from that offset).
    ///
    /// When `start == 0`, the existing file (if any) is deleted and a new
    /// sparse file of the full size is pre-allocated.
    ///
    /// `speed_bps`: bytes-per-second throttle, 0 = unlimited.
    pub async fn range_download(
        &mut self,
        start: u64,
        end: u64,
        speed_bps: u64,
    ) -> Result<u64, DownloadError> {
        use tokio::io::{AsyncSeekExt, AsyncWriteExt};

        // `/dev/null` / `NUL` is the documented prefetch-only
        // sink: writes are discarded through `tokio::io::sink`
        // instead of opening the device, so the regular-file
        // closure below never has to exempt a device path.
        let null_sink = is_null_sink(&self.file);

        // Open (and thereby validate) the data file BEFORE any
        // request: a non-regular file at the data path
        // (symlink to /dev/null, FIFO) must fail here, not
        // after a Range GET has been sent — the retry loop in
        // `percent_download` would otherwise re-request once
        // a minute forever against a path that can never
        // become writable. It also classifies that failure
        // non-retryable (InvalidData, ENXIO normalized).
        let mut opened: Option<tokio::fs::File> = None;
        if !null_sink && start > 0 && self.file.exists() {
            opened = Some(tokio::fs::File::from_std(
                etlp_core::open_regular_file_with_options(
                    &self.file,
                    std::fs::OpenOptions::new().write(true),
                )?,
            ));
        }

        let size = self.get_size().await?;

        if !null_sink {
            // A dangling symlink at the data path is invisible
            // to `exists()`: without removing the link itself
            // first, pre-allocation below would follow it and
            // create/truncate its target. `start == 0`
            // discards whatever is there anyway (the link,
            // never its target); a dangling link has no data
            // to resume from at any start.
            let dangling_link = std::fs::symlink_metadata(&self.file)
                .is_ok_and(|meta| meta.file_type().is_symlink())
                && !self.file.exists();
            if (start == 0 || dangling_link)
                && std::fs::symlink_metadata(&self.file).is_ok()
            {
                std::fs::remove_file(&self.file)?;
            }
        }
        if !null_sink && !self.file.exists() {
            // Pre-allocate a sparse file (Linux/macOS: truly sparse; Windows:
            // zero-filled). `create_new`, not `create` +
            // `truncate`: anything planted at the path after
            // the checks above (a dangling symlink above
            // all) must fail with `AlreadyExists` — which
            // the next retry resolves by removing it —
            // instead of being followed and truncated.
            if let Some(parent) = self.file.parent()
                && !parent.as_os_str().is_empty()
            {
                std::fs::create_dir_all(parent)?;
            }
            let f = etlp_core::open_regular_file_with_options(
                &self.file,
                std::fs::OpenOptions::new().create_new(true).write(true),
            )?;
            f.set_len(size)?;
        }

        // Still before the GET: open the (possibly just
        // pre-allocated) data file so an open failure never
        // costs a request.
        let mut file: std::pin::Pin<Box<dyn tokio::io::AsyncWrite + Send>> =
            if null_sink {
                Box::pin(tokio::io::sink())
            } else {
                let mut file = match opened {
                    Some(file) => file,
                    None => tokio::fs::File::from_std(
                        etlp_core::open_regular_file_with_options(
                            &self.file,
                            std::fs::OpenOptions::new().write(true),
                        )?,
                    ),
                };
                file.seek(std::io::SeekFrom::Start(start)).await?;
                Box::pin(file)
            };

        let range_header = format!("bytes={start}-{end}");
        let mut resp = self
            .client
            .get(&self.url)
            .header(reqwest::header::RANGE, &range_header)
            .send()
            .await?;

        let mut pos = start;
        // Throttle: sleep so throughput ≈ speed_bps.
        let chunk_sz = 1024u64 * 256; // target chunk size for rate calc
        let sleep_per_chunk = (chunk_sz * 1_000_000)
            .checked_div(speed_bps)
            .map(std::time::Duration::from_micros);

        while let Some(chunk) = resp.chunk().await? {
            if self.cancel.load(Ordering::Relaxed) {
                return Err(DownloadError::Cancelled);
            }
            if self.pause.load(Ordering::Relaxed) {
                return Err(DownloadError::Paused);
            }
            file.write_all(&chunk).await?;
            pos += chunk.len() as u64;
            if pos > end {
                break;
            }
            if let Some(d) = sleep_per_chunk {
                tokio::time::sleep(d).await;
            }
        }
        file.flush().await?;
        Ok(pos.min(end + 1).saturating_sub(1).min(end))
    }

    /// Download the fraction `start_frac..end_frac` of the file (0.0–1.0).
    ///
    /// Retries with exponential back-off on partial failures.
    /// `update`: when `true`, advances `self.progress` to `end_frac` on success.
    pub async fn percent_download(
        &mut self,
        start_frac: f64,
        end_frac: f64,
        speed_bps: u64,
        update: bool,
    ) -> Result<(), DownloadError> {
        let size = self.get_size().await?;
        info!(
            "dl: start {}% end {}% {}",
            (start_frac * 100.0) as u32,
            (end_frac * 100.0) as u32,
            self.id,
        );
        let byte_start = (size as f64 * start_frac) as u64;
        let byte_end = ((size as f64 * end_frac) as u64).saturating_sub(1);
        if byte_end < byte_start {
            return Ok(());
        }

        let mut pos = byte_start;
        let mut retry_sleep = std::time::Duration::from_secs(1);

        loop {
            match self.range_download(pos, byte_end, speed_bps).await {
                Ok(reached) if reached >= byte_end => break,
                Ok(reached) => {
                    error!(
                        "dl: partial download, retrying from {reached}. {}",
                        self.id
                    );
                    pos = reached;
                    tokio::time::sleep(retry_sleep).await;
                    retry_sleep = retry_sleep
                        .saturating_add(retry_sleep)
                        .min(std::time::Duration::from_secs(60));
                }
                Err(DownloadError::Cancelled | DownloadError::Paused) => {
                    return Err(DownloadError::Paused);
                }
                // A non-regular file at the data path can
                // never become writable by retrying; failing
                // fast also stops the once-a-minute Range GET
                // this loop would otherwise send forever.
                Err(DownloadError::Io(e))
                    if e.kind() == std::io::ErrorKind::InvalidData =>
                {
                    error!(
                        "dl: data path is not a regular file, \
                         not retrying: {e}. {}",
                        self.id
                    );
                    return Err(DownloadError::Io(e));
                }
                Err(e) => {
                    error!("dl: error {e}, retrying. {}", self.id);
                    tokio::time::sleep(retry_sleep).await;
                    retry_sleep = retry_sleep
                        .saturating_add(retry_sleep)
                        .min(std::time::Duration::from_secs(60));
                }
            }
        }

        if update {
            self.progress = end_frac;
        }
        Ok(())
    }

    /// Download the first 1 % and last 1 % of the file.
    ///
    /// This gives players enough metadata and index to start and seek without
    /// waiting for the full download.
    pub async fn download_first_last(&mut self) -> Result<(), DownloadError> {
        self.percent_download(0.0, 0.01, 0, false).await?;
        self.percent_download(0.99, 1.0, 0, false).await?;
        self.progress = 0.01;
        Ok(())
    }

    /// Cancel the download, release the lock, and delete all sidecar files.
    ///
    /// Returns `true` if any files were deleted.
    pub async fn cancel_download(&mut self) -> bool {
        self.cancel.store(true, Ordering::Relaxed);
        self.file_lock.unlock();
        let mut deleted = false;
        let paths = [
            self.file_lock.lock_path.clone(),
            self.file_lock.task_path.clone(),
            self.file.clone(),
        ];
        for path in &paths {
            // `symlink_metadata`, not `exists`: a dangling
            // symlink at any of these paths is still a file
            // to clean up, and `remove_file` removes the
            // link itself.
            if std::fs::symlink_metadata(path).is_ok() {
                match std::fs::remove_file(path) {
                    Ok(()) => deleted = true,
                    Err(e) => info!(
                        "dl: file is locked, cannot delete: {e}. {}",
                        self.id
                    ),
                }
            }
        }
        if deleted {
            info!("dl: delete done {}", self.id);
        }
        deleted
    }
}

// ── Tests ─────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn make_client() -> reqwest::Client {
        reqwest::Client::new()
    }

    #[test]
    fn null_sink_is_platform_specific() {
        assert!(is_null_sink(Path::new("/dev/null")));
        assert!(!is_null_sink(Path::new("/dev/null2")));
        assert!(!is_null_sink(Path::new("video.mkv")));
        // `NUL` discards only where it names the Windows device;
        // elsewhere it is a regular file that must be written.
        #[cfg(windows)]
        {
            assert!(is_null_sink(Path::new("NUL")));
            assert!(is_null_sink(Path::new(r"C:\cache\nul")));
        }
        #[cfg(not(windows))]
        {
            assert!(!is_null_sink(Path::new("NUL")));
            assert!(!is_null_sink(Path::new("/cache/nul")));
        }
    }

    #[test]
    fn new_without_existing_file_acquires_lock() {
        let tmp = TempDir::new().unwrap();
        let dl = Downloader::new(
            "http://example.com/video.mkv".into(),
            "video.mkv".into(),
            make_client(),
            tmp.path(),
            None,
        )
        .unwrap();
        assert!(dl.file_lock.has_lock);
        assert!(!dl.is_done);
    }

    #[test]
    fn second_instance_same_id_fails_lock() {
        let tmp = TempDir::new().unwrap();
        let dl1 = Downloader::new(
            "http://example.com/video.mkv".into(),
            "video.mkv".into(),
            make_client(),
            tmp.path(),
            None,
        )
        .unwrap();
        assert!(dl1.file_lock.has_lock);

        let dl2 = Downloader::new(
            "http://example.com/video.mkv".into(),
            "video.mkv".into(),
            make_client(),
            tmp.path(),
            None,
        )
        .unwrap();
        assert!(!dl2.file_lock.has_lock);
    }

    #[test]
    fn restore_state_reads_saved_json() {
        let tmp = TempDir::new().unwrap();
        let mut dl = Downloader::new(
            "http://example.com/v.mkv".into(),
            "v.mkv".into(),
            make_client(),
            tmp.path(),
            None,
        )
        .unwrap();
        dl.size = Some(1_000_000);
        dl.progress = 0.5;
        dl.save_state().unwrap();

        drop(dl); // releases lock

        let dl2 = Downloader::new(
            "http://example.com/v.mkv".into(),
            "v.mkv".into(),
            make_client(),
            tmp.path(),
            None,
        )
        .unwrap();
        assert!((dl2.progress - 0.5).abs() < f64::EPSILON);
        assert_eq!(dl2.size, Some(1_000_000));
    }

    #[tokio::test]
    async fn get_size_reads_content_length() {
        let server = MockServer::start().await;
        Mock::given(method("HEAD"))
            .and(path("/v.mkv"))
            .respond_with(
                ResponseTemplate::new(200)
                    .append_header("Content-Length", "4096000"),
            )
            .mount(&server)
            .await;

        let tmp = TempDir::new().unwrap();
        let url = format!("{}/v.mkv", server.uri());
        let mut dl = Downloader::new(
            url,
            "v.mkv".into(),
            make_client(),
            tmp.path(),
            None,
        )
        .unwrap();
        assert_eq!(dl.get_size().await.unwrap(), 4_096_000);
        assert_eq!(dl.size, Some(4_096_000));
    }

    #[tokio::test]
    async fn percent_download_writes_to_file() {
        let data = vec![0xABu8; 1024];
        let server = MockServer::start().await;

        Mock::given(method("HEAD"))
            .and(path("/tiny.bin"))
            .respond_with(
                ResponseTemplate::new(200)
                    .append_header("Content-Length", "1024"),
            )
            .mount(&server)
            .await;

        Mock::given(method("GET"))
            .and(path("/tiny.bin"))
            .respond_with(ResponseTemplate::new(206).set_body_bytes(data))
            .mount(&server)
            .await;

        let tmp = TempDir::new().unwrap();
        let url = format!("{}/tiny.bin", server.uri());
        let mut dl = Downloader::new(
            url,
            "tiny.bin".into(),
            make_client(),
            tmp.path(),
            None,
        )
        .unwrap();
        dl.percent_download(0.0, 0.1, 0, true).await.unwrap();
        assert!(dl.file.exists());
        assert!((dl.progress - 0.1).abs() < f64::EPSILON);
    }

    #[tokio::test]
    async fn cancel_download_removes_files() {
        let server = MockServer::start().await;
        Mock::given(method("HEAD"))
            .and(path("/c.mkv"))
            .respond_with(
                ResponseTemplate::new(200)
                    .append_header("Content-Length", "8192"),
            )
            .mount(&server)
            .await;

        let tmp = TempDir::new().unwrap();
        let url = format!("{}/c.mkv", server.uri());
        let mut dl = Downloader::new(
            url,
            "c.mkv".into(),
            make_client(),
            tmp.path(),
            None,
        )
        .unwrap();
        // Save state so task_file exists.
        dl.save_state().unwrap();
        dl.cancel_download().await;
        // Task JSON should be gone.
        assert!(!dl.file_lock.task_path.exists());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn non_regular_data_path_fails_without_any_get() {
        // Symlink to /dev/null (or a FIFO) at the data path
        // with start > 0: percent_download must fail fast
        // with InvalidData and send zero GETs, not retry
        // once a minute forever.
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(206))
            .expect(0)
            .mount(&server)
            .await;
        let tmp = TempDir::new().unwrap();
        let url = format!("{}/v.mkv", server.uri());
        let mut dl = Downloader::new(
            url,
            "v.mkv".into(),
            make_client(),
            tmp.path(),
            None,
        )
        .unwrap();
        dl.size = Some(1_000_000);
        std::os::unix::fs::symlink("/dev/null", &dl.file)
            .expect("symlink data path to /dev/null");
        let err = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            dl.percent_download(0.5, 0.6, 0, true),
        )
        .await
        .expect("must not retry forever")
        .expect_err("non-regular data path must error");
        assert!(
            matches!(
                err,
                DownloadError::Io(ref e)
                    if e.kind() == std::io::ErrorKind::InvalidData
            ),
            "expected InvalidData, got {err:?}"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn dangling_symlink_data_path_is_replaced_not_followed() {
        // A dangling symlink at the data path is invisible
        // to `exists()`; pre-allocation must remove the
        // link and create a fresh regular file instead of
        // following it and creating/truncating its target.
        // Both entry shapes: fresh download (start == 0)
        // and resume (start > 0, nothing to resume from).
        let data = vec![0xCDu8; 1024];
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/v.mkv"))
            .respond_with(ResponseTemplate::new(206).set_body_bytes(data))
            .mount(&server)
            .await;

        for (start_frac, end_frac) in [(0.0, 0.1), (0.5, 0.6)] {
            let tmp = TempDir::new().unwrap();
            let url = format!("{}/v.mkv", server.uri());
            let mut dl = Downloader::new(
                url,
                "v.mkv".into(),
                make_client(),
                tmp.path(),
                None,
            )
            .unwrap();
            dl.size = Some(1024);
            let victim = tmp.path().join("victim.bin");
            std::os::unix::fs::symlink(&victim, &dl.file)
                .expect("plant dangling symlink at data path");
            dl.percent_download(start_frac, end_frac, 0, true)
                .await
                .unwrap();
            assert!(
                !victim.exists(),
                "dangling link target must not be created"
            );
            let meta = std::fs::symlink_metadata(&dl.file).unwrap();
            assert!(
                meta.file_type().is_file(),
                "data path must be a fresh regular file, not a link"
            );
            // Pre-allocated to full size; the mock chunk
            // may extend it further on the resume shape.
            assert!(meta.len() >= 1024);
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn cancel_download_removes_dangling_symlink() {
        let tmp = TempDir::new().unwrap();
        let mut dl = Downloader::new(
            "http://example.com/v.mkv".into(),
            "v.mkv".into(),
            make_client(),
            tmp.path(),
            None,
        )
        .unwrap();
        std::os::unix::fs::symlink(tmp.path().join("gone.bin"), &dl.file)
            .expect("plant dangling symlink at data path");
        assert!(dl.cancel_download().await);
        assert!(
            std::fs::symlink_metadata(&dl.file).is_err(),
            "dangling link itself must be removed"
        );
    }

    #[cfg(unix)]
    #[test]
    fn task_json_fifo_save_and_restore_fail_fast() {
        let tmp = TempDir::new().unwrap();
        let mut dl = Downloader::new(
            "http://example.com/video.mkv".into(),
            "video.mkv".into(),
            make_client(),
            tmp.path(),
            None,
        )
        .unwrap();
        let fifo = tmp.path().join("task.json.fifo");
        let status = std::process::Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .unwrap();
        assert!(status.success());
        dl.file_lock.task_path = fifo;
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let restored = dl.restore_state();
            let saved = dl.save_state();
            let _ = tx.send((restored, saved.is_err()));
        });
        let (restored, save_failed) = rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("task JSON save/restore blocked on FIFO");
        assert!(!restored, "FIFO task JSON restores nothing");
        assert!(save_failed, "save to FIFO must error");
    }
}

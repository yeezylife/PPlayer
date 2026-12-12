#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

/// Windows Portable updater: waits for the main process to exit, copies
/// update files into the install dir, cleans up staging artifacts, then
/// re-launches the application.
///
/// Invoked by the main application before it calls `app.exit(0)`:
///   updater-runner.exe --pid <PID> --update-dir <dir> --install-dir <dir> --exe <path>
use std::{
    fs::{self, OpenOptions},
    io::Write as _,
    path::{Path, PathBuf},
    process::Command,
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use clap::Parser;
use sysinfo::System;

const WAIT_TIMEOUT: Duration = Duration::from_secs(60);
const WAIT_POLL_INTERVAL: Duration = Duration::from_millis(250);
const COPY_RETRY_LIMIT: usize = 5;
const COPY_RETRY_DELAY: Duration = Duration::from_millis(200);

#[derive(Parser)]
#[command(name = "updater", about = "ETLP Windows Portable updater")]
struct Args {
    /// PID of the main application to wait for.
    #[arg(long)]
    pid: u32,

    /// Directory containing the extracted update files.
    #[arg(long)]
    update_dir: PathBuf,

    /// Installation directory to copy files into.
    #[arg(long)]
    install_dir: PathBuf,

    /// Path to the main executable to relaunch after update.
    #[arg(long)]
    exe: PathBuf,
}

fn main() {
    let args = Args::parse();
    if !wait_for_pid(args.pid, WAIT_TIMEOUT) {
        log_error(
            &args.install_dir,
            &format!(
                "timed out waiting for pid {} to exit after {}s; aborting update to avoid partial overwrite",
                args.pid,
                WAIT_TIMEOUT.as_secs()
            ),
        );
        return;
    }
    match apply_update(&args.update_dir, &args.install_dir) {
        Ok(()) => {
            cleanup_staging(&args.update_dir);
            relaunch(&args.exe, &args.install_dir);
        }
        Err(e) => {
            log_error(&args.install_dir, &format!("update failed: {e}"));
            // Still relaunch so the user is not left with no application.
            relaunch(&args.exe, &args.install_dir);
        }
    }
}

/// Polls sysinfo until the process with `pid` is no longer alive, or until
/// `timeout` elapses. Returns `true` if the process exited before the timeout.
fn wait_for_pid(pid: u32, timeout: Duration) -> bool {
    let target = sysinfo::Pid::from_u32(pid);
    let mut sys = System::new();
    let deadline = Instant::now() + timeout;
    loop {
        sys.refresh_processes(
            sysinfo::ProcessesToUpdate::Some(&[target]),
            true,
        );
        if sys.process(target).is_none() {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        thread::sleep(WAIT_POLL_INTERVAL);
    }
}

/// Copies all files from `src` into `dest`, creating subdirectories as needed.
/// Returns `Err` on the first unrecoverable I/O failure; previously-written
/// files are left in place.
fn apply_update(src: &Path, dest: &Path) -> Result<(), String> {
    copy_dir(src, dest, src)
}

fn copy_dir(src: &Path, dest: &Path, root: &Path) -> Result<(), String> {
    let entries = fs::read_dir(src)
        .map_err(|e| format!("read_dir {}: {e}", src.display()))?;

    for entry in entries {
        let entry = entry.map_err(|e| format!("read entry: {e}"))?;
        let src_path = entry.path();

        // Build relative path from the update root to determine the
        // corresponding destination path.
        let relative = src_path
            .strip_prefix(root)
            .map_err(|e| format!("strip prefix: {e}"))?;

        // Zip-slip guard: reject any component that resolves up the tree.
        if relative
            .components()
            .any(|c| matches!(c, std::path::Component::ParentDir))
        {
            return Err(format!("unsafe path: {}", relative.display()));
        }

        let dest_path = dest.join(relative);

        if src_path.is_dir() {
            fs::create_dir_all(&dest_path)
                .map_err(|e| format!("mkdir {}: {e}", dest_path.display()))?;
            copy_dir(&src_path, dest, root)?;
        } else {
            if let Some(parent) = dest_path.parent() {
                fs::create_dir_all(parent)
                    .map_err(|e| format!("mkdir {}: {e}", parent.display()))?;
            }
            copy_file_with_retry(&src_path, &dest_path)?;
        }
    }
    Ok(())
}

/// Copy a single file with short retries to tolerate transient Windows file
/// handle locks right after the main process exits.
fn copy_file_with_retry(src: &Path, dest: &Path) -> Result<(), String> {
    let mut last_err = None;
    for attempt in 0..COPY_RETRY_LIMIT {
        match fs::copy(src, dest) {
            Ok(_) => return Ok(()),
            Err(e) => {
                let is_retryable =
                    matches!(
                        e.kind(),
                        std::io::ErrorKind::PermissionDenied
                            | std::io::ErrorKind::Other
                    ) || matches!(e.raw_os_error(), Some(5 | 32 | 33));
                last_err = Some(e);
                if !is_retryable || attempt + 1 >= COPY_RETRY_LIMIT {
                    break;
                }
                thread::sleep(COPY_RETRY_DELAY);
            }
        }
    }
    let detail = last_err
        .map(|e| e.to_string())
        .unwrap_or_else(|| "unknown error".to_owned());
    Err(format!(
        "copy {} -> {}: {detail}",
        src.display(),
        dest.display()
    ))
}

/// Remove the extracted staging directory (`update/tmp`) and any `.zip`
/// archives left in its parent `update/` directory. Best-effort: the running
/// `updater-runner.exe` itself cannot be deleted on Windows and is ignored.
fn cleanup_staging(update_dir: &Path) {
    let _ = fs::remove_dir_all(update_dir);
    let Some(parent) = update_dir.parent() else {
        return;
    };
    let is_update_dir = parent
        .file_name()
        .is_some_and(|n| n.eq_ignore_ascii_case("update"));
    if !is_update_dir {
        return;
    }
    let Ok(entries) = fs::read_dir(parent) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let is_zip = path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("zip"));
        if is_zip {
            let _ = fs::remove_file(path);
        }
    }
}

fn log_error(install_dir: &Path, message: &str) {
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let line = format!("[{ts}] [updater] {message}\n");

    let log_dir = install_dir.join("data").join("log");
    let log_path = if log_dir.is_dir() {
        log_dir.join("updater.log")
    } else {
        install_dir.join("updater.log")
    };
    if let Ok(mut file) =
        OpenOptions::new().create(true).append(true).open(&log_path)
    {
        let _ = file.write_all(line.as_bytes());
    }
}

fn relaunch(exe: &Path, install_dir: &Path) {
    if let Err(e) = Command::new(exe).spawn() {
        log_error(
            install_dir,
            &format!("failed to relaunch {}: {e}", exe.display()),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unique_test_dir(
        tag: &str,
    ) -> Result<PathBuf, Box<dyn std::error::Error>> {
        let ts = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "etlp_updater_test_{tag}_{}_{ts}",
            std::process::id()
        ));
        fs::create_dir_all(&dir)?;
        Ok(dir)
    }

    #[test]
    fn apply_update_copies_nested_files()
    -> Result<(), Box<dyn std::error::Error>> {
        let root = unique_test_dir("copy")?;
        let src = root.join("src");
        let dest = root.join("dest");
        fs::create_dir_all(src.join("sub"))?;
        fs::write(src.join("app.exe"), b"new-bin")?;
        fs::write(src.join("sub").join("data.txt"), b"hello")?;

        apply_update(&src, &dest)?;

        assert_eq!(fs::read(dest.join("app.exe"))?, b"new-bin");
        assert_eq!(fs::read(dest.join("sub").join("data.txt"))?, b"hello");

        let _ = fs::remove_dir_all(&root);
        Ok(())
    }

    #[test]
    fn cleanup_staging_removes_tmp_and_zip_but_keeps_runner()
    -> Result<(), Box<dyn std::error::Error>> {
        let root = unique_test_dir("cleanup")?;
        let update_dir = root.join("update");
        let tmp_dir = update_dir.join("tmp");
        fs::create_dir_all(&tmp_dir)?;
        fs::write(tmp_dir.join("app.exe"), b"bin")?;
        fs::write(update_dir.join("Genshin-portable-x64-0.2.3.zip"), b"zip")?;
        fs::write(update_dir.join("updater-runner.exe"), b"runner")?;

        cleanup_staging(&tmp_dir);

        assert!(!tmp_dir.exists());
        assert!(!update_dir.join("Genshin-portable-x64-0.2.3.zip").exists());
        assert!(update_dir.join("updater-runner.exe").exists());

        let _ = fs::remove_dir_all(&root);
        Ok(())
    }
}

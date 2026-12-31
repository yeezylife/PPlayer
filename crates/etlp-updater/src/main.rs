#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

/// Windows Portable updater: waits for the main process to exit, copies
/// update files into the install dir, cleans up staging artifacts, then
/// re-launches the application.
///
/// Invoked by the main application before it calls `app.exit(0)`:
///   updater-runner.exe --pid <PID> --update-dir <dir> --install-dir <dir> --exe <path>
use std::{
    fs,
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
const PREFERRED_NEW_MAIN_EXE: &str = "Kiseki.exe";
/// Main-executable names a cross-name handoff may switch to, in priority
/// order. Anything else in the update root (helpers such as `Player.exe`,
/// `updater.exe`, or an unknown sole `.exe` from a bad package) must never
/// become the new main program or trigger deletion of the current one.
const KNOWN_MAIN_EXES: &[&str] = &[PREFERRED_NEW_MAIN_EXE, "Genshin.exe"];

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
            let next_exe = resolve_relaunch_exe(
                &args.update_dir,
                &args.install_dir,
                &args.exe,
            );
            cleanup_staging(&args.update_dir);
            if relaunch(&next_exe, &args.install_dir) {
                remove_superseded_exe(&args.exe, &next_exe, &args.install_dir);
            } else if !exe_name_eq(&args.exe, &next_exe) {
                let _ = relaunch(&args.exe, &args.install_dir);
            }
        }
        Err(e) => {
            log_error(&args.install_dir, &format!("update failed: {e}"));
            // Still relaunch so the user is not left with no application.
            let _ = relaunch(&args.exe, &args.install_dir);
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

/// Copy `src` over `dest` through the regular-file
/// primitives: a FIFO or device swapped in at either path
/// (the update directory is predictable) fails fast instead
/// of blocking the updater, and the destination keeps the
/// source permissions like `fs::copy`.
fn copy_regular_file(src: &Path, dest: &Path) -> std::io::Result<u64> {
    let mut source = etlp_core::open_regular_file(src)?;
    let permissions = source.metadata()?.permissions();
    let mut target = etlp_core::open_regular_file_with_options(
        dest,
        std::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true),
    )?;
    let copied = std::io::copy(&mut source, &mut target)?;
    target.set_permissions(permissions)?;
    Ok(copied)
}

/// Copy a single file with short retries to tolerate transient Windows file
/// handle locks right after the main process exits.
fn copy_file_with_retry(src: &Path, dest: &Path) -> Result<(), String> {
    let mut last_err = None;
    for attempt in 0..COPY_RETRY_LIMIT {
        match copy_regular_file(src, dest) {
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

/// Returns whether two paths share the same ASCII-case-insensitive filename.
fn exe_name_eq(a: &Path, b: &Path) -> bool {
    match (a.file_name(), b.file_name()) {
        (Some(fa), Some(fb)) => fa
            .to_string_lossy()
            .eq_ignore_ascii_case(&fb.to_string_lossy()),
        _ => false,
    }
}

/// Resolve which main executable inside `install_dir` should be launched after
/// copying `update_dir` into `install_dir`.
///
/// Supports cross-name transitions (such as `Genshin.exe` -> `Kiseki.exe`)
/// between known main-executable names only:
/// 1. If `update_dir` root contains a known main exe (`Kiseki.exe` first,
///    then `Genshin.exe`) and it is present in `install_dir`, prefer it.
/// 2. Otherwise, if `update_dir` root contains the current executable name,
///    keep `current_exe`.
/// 3. Otherwise keep `current_exe`: an unknown sole `.exe` (helper such as
///    `Player.exe`, or a bad package) never becomes the main program, so the
///    superseded-exe removal below can never delete the real one for it.
fn resolve_relaunch_exe(
    update_dir: &Path,
    install_dir: &Path,
    current_exe: &Path,
) -> PathBuf {
    let Ok(entries) = fs::read_dir(update_dir) else {
        return current_exe.to_path_buf();
    };

    let current_name = current_exe
        .file_name()
        .map(|n| n.to_string_lossy().into_owned());
    let mut has_current_name = false;
    // Known-name candidates present in both update root and install dir,
    // indexed by KNOWN_MAIN_EXES priority.
    let mut known_candidates: Vec<Option<PathBuf>> =
        vec![None; KNOWN_MAIN_EXES.len()];

    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let is_exe = path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("exe"));
        if !is_exe {
            continue;
        }
        let file_name = entry.file_name();
        let name_str = file_name.to_string_lossy();

        if let Some(idx) = KNOWN_MAIN_EXES
            .iter()
            .position(|known| name_str.eq_ignore_ascii_case(known))
        {
            let dest = install_dir.join(&file_name);
            if dest.is_file()
                && let Some(slot) = known_candidates.get_mut(idx)
            {
                *slot = Some(dest);
            }
        }
        if current_name
            .as_deref()
            .is_some_and(|cur| name_str.eq_ignore_ascii_case(cur))
        {
            has_current_name = true;
        }
    }

    // A known name equal to the current exe is just the same-brand update;
    // it resolves to current_exe either way. Prefer the highest-priority
    // known candidate, then the current name.
    if let Some(candidate) = known_candidates.into_iter().flatten().next() {
        return candidate;
    }
    if has_current_name {
        return current_exe.to_path_buf();
    }
    current_exe.to_path_buf()
}

/// Remove the superseded executable (e.g. `Genshin.exe`) after a cross-name
/// handoff to `new_exe` (e.g. `Kiseki.exe`). Best-effort: failure is logged and
/// never blocks launching `new_exe`.
fn remove_superseded_exe(old_exe: &Path, new_exe: &Path, install_dir: &Path) {
    if exe_name_eq(old_exe, new_exe) || !new_exe.is_file() || !old_exe.is_file()
    {
        return;
    }

    let same_install_dir = match (
        old_exe.parent().and_then(|p| fs::canonicalize(p).ok()),
        fs::canonicalize(install_dir).ok(),
    ) {
        (Some(old_parent), Some(install_canon)) => old_parent == install_canon,
        _ => old_exe.parent() == Some(install_dir),
    };
    if !same_install_dir {
        return;
    }

    let mut last_err = None;
    for attempt in 0..COPY_RETRY_LIMIT {
        match fs::remove_file(old_exe) {
            Ok(()) => return,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return,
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
    if let Some(e) = last_err {
        log_error(
            install_dir,
            &format!(
                "failed to remove superseded executable {}: {e}",
                old_exe.display()
            ),
        );
    }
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
    if let Ok(mut file) = etlp_core::open_regular_file_append(&log_path) {
        let _ = file.write_all(line.as_bytes());
    }
}

fn relaunch(exe: &Path, install_dir: &Path) -> bool {
    match Command::new(exe).spawn() {
        Ok(_) => true,
        Err(e) => {
            log_error(
                install_dir,
                &format!("failed to relaunch {}: {e}", exe.display()),
            );
            false
        }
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

    #[test]
    fn rebrand_switches_from_genshin_to_kiseki_and_removes_old_exe()
    -> Result<(), Box<dyn std::error::Error>> {
        let root = unique_test_dir("rebrand")?;
        let install_dir = root.join("portable");
        let update_dir = install_dir.join("update").join("tmp");

        fs::create_dir_all(install_dir.join("config"))?;
        fs::create_dir_all(install_dir.join("data"))?;
        fs::create_dir_all(update_dir.join("data"))?;

        let old_exe = install_dir.join("Genshin.exe");
        fs::write(&old_exe, b"old-genshin")?;
        fs::write(install_dir.join("updater.exe"), b"old-updater")?;
        fs::write(
            install_dir.join("config").join("config.toml"),
            b"port=58000",
        )?;
        fs::write(install_dir.join("data").join("session.json"), b"{}")?;

        fs::write(update_dir.join("Kiseki.exe"), b"new-kiseki")?;
        fs::write(update_dir.join("updater.exe"), b"new-updater")?;
        fs::write(update_dir.join("data").join("app_icon.png"), b"png")?;

        apply_update(&update_dir, &install_dir)?;
        let next_exe =
            resolve_relaunch_exe(&update_dir, &install_dir, &old_exe);
        remove_superseded_exe(&old_exe, &next_exe, &install_dir);
        cleanup_staging(&update_dir);

        assert_eq!(next_exe, install_dir.join("Kiseki.exe"));
        assert_eq!(fs::read(&next_exe)?, b"new-kiseki");
        assert!(!old_exe.exists(), "superseded Genshin.exe must be removed");
        assert_eq!(
            fs::read(install_dir.join("config").join("config.toml"))?,
            b"port=58000"
        );
        assert_eq!(
            fs::read(install_dir.join("data").join("session.json"))?,
            b"{}"
        );

        let _ = fs::remove_dir_all(&root);
        Ok(())
    }

    #[test]
    fn same_brand_and_case_only_updates_preserve_main_exe()
    -> Result<(), Box<dyn std::error::Error>> {
        let root = unique_test_dir("same_brand")?;
        let install_dir = root.join("portable");
        let update_dir = install_dir.join("update").join("tmp");
        fs::create_dir_all(&install_dir)?;
        fs::create_dir_all(&update_dir)?;

        let old_exe = install_dir.join("Genshin.exe");
        fs::write(&old_exe, b"v0.3.0")?;
        fs::write(update_dir.join("Genshin.exe"), b"v0.3.1")?;
        fs::write(update_dir.join("updater.exe"), b"updater")?;

        apply_update(&update_dir, &install_dir)?;
        let next_exe =
            resolve_relaunch_exe(&update_dir, &install_dir, &old_exe);
        remove_superseded_exe(&old_exe, &next_exe, &install_dir);

        assert_eq!(next_exe, old_exe);
        assert_eq!(fs::read(&old_exe)?, b"v0.3.1");

        // Case-only difference on case-insensitive Windows FS must never delete
        // the newly copied executable.
        let lower_kiseki = install_dir.join("kiseki.exe");
        let upper_kiseki = install_dir.join("Kiseki.exe");
        fs::write(&upper_kiseki, b"kiseki-bin")?;
        remove_superseded_exe(&lower_kiseki, &upper_kiseki, &install_dir);
        assert!(upper_kiseki.is_file());

        let _ = fs::remove_dir_all(&root);
        Ok(())
    }

    #[test]
    fn resolver_rejects_unknown_sole_exe_and_keeps_current()
    -> Result<(), Box<dyn std::error::Error>> {
        // Portable packages also ship helpers such as Player.exe; if the
        // main exe is missing from a bad/incomplete package, the sole
        // helper must not become the main program (which would also
        // delete the real Genshin.exe as "superseded").
        for sole_name in ["Player.exe", "SomethingElse.exe"] {
            let root = unique_test_dir("unknown_sole")?;
            let install_dir = root.join("portable");
            let update_dir = install_dir.join("update").join("tmp");
            fs::create_dir_all(&install_dir)?;
            fs::create_dir_all(&update_dir)?;

            let old_exe = install_dir.join("Genshin.exe");
            fs::write(&old_exe, b"old-genshin")?;
            fs::write(update_dir.join(sole_name), b"helper")?;
            fs::write(update_dir.join("updater.exe"), b"new-updater")?;

            apply_update(&update_dir, &install_dir)?;
            let next_exe =
                resolve_relaunch_exe(&update_dir, &install_dir, &old_exe);
            remove_superseded_exe(&old_exe, &next_exe, &install_dir);

            assert_eq!(next_exe, old_exe, "sole {sole_name} must be rejected");
            assert!(old_exe.is_file(), "current exe must not be deleted");

            let _ = fs::remove_dir_all(&root);
        }
        Ok(())
    }

    #[test]
    fn resolver_ignores_updater_helper_when_no_new_main_exe()
    -> Result<(), Box<dyn std::error::Error>> {
        let root = unique_test_dir("helper_only")?;
        let install_dir = root.join("portable");
        let update_dir = install_dir.join("update").join("tmp");
        fs::create_dir_all(&install_dir)?;
        fs::create_dir_all(&update_dir)?;

        let old_exe = install_dir.join("Genshin.exe");
        fs::write(&old_exe, b"old-genshin")?;
        fs::write(update_dir.join("updater.exe"), b"new-updater")?;

        apply_update(&update_dir, &install_dir)?;
        let next_exe =
            resolve_relaunch_exe(&update_dir, &install_dir, &old_exe);
        remove_superseded_exe(&old_exe, &next_exe, &install_dir);

        assert_eq!(next_exe, old_exe);
        assert!(old_exe.is_file());

        let _ = fs::remove_dir_all(&root);
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn copy_regular_file_rejects_fifo_without_blocking()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = unique_test_dir("fifo_copy")?;
        let src = dir.join("src.bin");
        fs::write(&src, b"payload")?;
        let dest = dir.join("dest.bin");
        let status =
            std::process::Command::new("mkfifo").arg(&dest).status()?;
        assert!(status.success());
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(copy_regular_file(&src, &dest));
        });
        let result = rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("copy blocked on FIFO dest");
        assert!(result.is_err(), "FIFO dest must error");
        let _ = fs::remove_dir_all(&dir);
        Ok(())
    }
}

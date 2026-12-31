//! Privileged filesystem fallbacks for Windows-only write operations.
//!
//! Normal writes always run in-process first. These helpers are used only after
//! a write fails with permission denied, so portable installs in protected
//! directories can still clear logs/cache or save config after a UAC prompt.

use std::io::Write as _;
use std::path::Path;

#[cfg(target_os = "windows")]
use std::os::windows::process::CommandExt as _;

/// Stage `bytes` in an unpredictable temp file for an elevated copy.
///
/// The name is random and the file is created `O_EXCL` by
/// `tempfile`, so a symlink pre-placed at a guessed
/// `kiseki-…-{pid}.toml` path in the shared temp dir can never
/// redirect the write onto its target (the old pid/counter names
/// were guessable, and `write_config_str` deliberately follows
/// symlinks for dotfiles setups). The returned [`tempfile::TempPath`]
/// deletes the file on drop; the handle is already closed, so the
/// elevated copy can read it on Windows.
pub fn stage_temp_bytes(
    prefix: &str,
    suffix: &str,
    bytes: &[u8],
) -> Result<tempfile::TempPath, String> {
    let mut tmp = tempfile::Builder::new()
        .prefix(prefix)
        .suffix(suffix)
        .tempfile()
        .map_err(|e| format!("create temp file: {e}"))?;
    tmp.write_all(bytes)
        .and_then(|()| tmp.as_file().sync_all())
        .map_err(|e| format!("write temp file: {e}"))?;
    Ok(tmp.into_temp_path())
}

/// Stage config text exactly as `etlp_config::write_config_str`
/// would write it (BOM handling included), but into an
/// unpredictable temp file instead of a guessed path. See
/// [`stage_temp_bytes`] for why the path must not be guessable.
pub fn stage_temp_config(
    prefix: &str,
    content: &str,
) -> Result<tempfile::TempPath, String> {
    let body = content.strip_prefix('\u{feff}').unwrap_or(content);
    let mut bytes = Vec::with_capacity(body.len() + 3);
    #[cfg(target_os = "windows")]
    bytes.extend_from_slice(&[0xEF, 0xBB, 0xBF]);
    bytes.extend_from_slice(body.as_bytes());
    stage_temp_bytes(prefix, ".toml", &bytes)
}

#[cfg(target_os = "windows")]
fn quote_ps_string(value: &str) -> String {
    format!("'{}'", value.replace('\'', "''"))
}

#[cfg(target_os = "windows")]
fn run_powershell_elevated(script: &str) -> Result<(), String> {
    const CREATE_NO_WINDOW: u32 = 0x08000000;
    let status = std::process::Command::new("powershell.exe")
        .args([
            "-NoProfile",
            "-ExecutionPolicy",
            "Bypass",
            "-Command",
            &format!(
                "$p = Start-Process -Verb RunAs -WindowStyle Hidden -Wait \
                 -PassThru -FilePath powershell.exe -ArgumentList \
                 @('-NoLogo','-NoProfile','-NonInteractive','-ExecutionPolicy',\
                 'Bypass','-WindowStyle','Hidden','-Command', {}); \
                 exit $p.ExitCode",
                quote_ps_string(script)
            ),
        ])
        .creation_flags(CREATE_NO_WINDOW)
        .status()
        .map_err(|e| format!("request elevation: {e}"))?;

    if status.success() {
        Ok(())
    } else {
        Err(format!(
            "elevated operation failed with code {}",
            status.code().unwrap_or(-1)
        ))
    }
}

#[cfg(target_os = "windows")]
pub fn truncate_file(path: &Path) -> Result<(), String> {
    let target = quote_ps_string(&path.to_string_lossy());
    run_powershell_elevated(&format!(
        "if (Test-Path -LiteralPath {target}) {{ \
         $fs = [System.IO.File]::Open({target}, 'Open', 'Write', 'ReadWrite'); \
         try {{ $fs.SetLength(0) }} finally {{ $fs.Dispose() }} \
         }}"
    ))
}

#[cfg(not(target_os = "windows"))]
pub fn truncate_file(path: &Path) -> Result<(), String> {
    let _ = path;
    Err("elevation is only supported on Windows".to_owned())
}

pub fn truncate_file_after_permission_denied(
    path: &Path,
    error: &std::io::Error,
) -> Result<(), String> {
    if error.kind() == std::io::ErrorKind::PermissionDenied {
        truncate_file(path)
    } else {
        Err(error.to_string())
    }
}

pub fn create_dir_all(path: &Path) -> Result<(), String> {
    match std::fs::create_dir_all(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
            create_dir_all_elevated(path)
        }
        Err(e) => Err(e.to_string()),
    }
}

pub fn write_file(path: &Path, bytes: &[u8]) -> Result<(), String> {
    match etlp_core::write_regular_file(path, bytes) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
            let tmp = stage_temp_bytes("etlp-elevated-write-", "", bytes)?;
            copy_file(&tmp, path)
        }
        Err(e) => Err(e.to_string()),
    }
}

pub fn remove_file_if_exists(path: &Path) -> Result<(), String> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
            remove_file(path)
        }
        Err(e) => Err(e.to_string()),
    }
}

#[cfg(target_os = "windows")]
pub fn remove_file(path: &Path) -> Result<(), String> {
    let target = quote_ps_string(&path.to_string_lossy());
    run_powershell_elevated(&format!(
        "if (Test-Path -LiteralPath {target}) {{ \
         Remove-Item -LiteralPath {target} -Force \
         }}"
    ))
}

#[cfg(not(target_os = "windows"))]
pub fn remove_file(path: &Path) -> Result<(), String> {
    let _ = path;
    Err("elevation is only supported on Windows".to_owned())
}

#[cfg(target_os = "windows")]
fn create_dir_all_elevated(path: &Path) -> Result<(), String> {
    let target = quote_ps_string(&path.to_string_lossy());
    run_powershell_elevated(&format!(
        "New-Item -ItemType Directory -Force -Path {target} | Out-Null"
    ))
}

#[cfg(not(target_os = "windows"))]
fn create_dir_all_elevated(path: &Path) -> Result<(), String> {
    let _ = path;
    Err("elevation is only supported on Windows".to_owned())
}

#[cfg(target_os = "windows")]
pub fn remove_dir_all(path: &Path) -> Result<(), String> {
    let target = quote_ps_string(&path.to_string_lossy());
    run_powershell_elevated(&format!(
        "if (Test-Path -LiteralPath {target}) {{ \
         Remove-Item -LiteralPath {target} -Recurse -Force \
         }}"
    ))
}

#[cfg(not(target_os = "windows"))]
pub fn remove_dir_all(path: &Path) -> Result<(), String> {
    let _ = path;
    Err("elevation is only supported on Windows".to_owned())
}

#[cfg(target_os = "windows")]
pub fn copy_file(source: &Path, target: &Path) -> Result<(), String> {
    let source = quote_ps_string(&source.to_string_lossy());
    let target = quote_ps_string(&target.to_string_lossy());
    run_powershell_elevated(&format!(
        "$parent = Split-Path -LiteralPath {target}; \
         if ($parent) {{ New-Item -ItemType Directory -Force -Path $parent | Out-Null }}; \
         Copy-Item -LiteralPath {source} -Destination {target} -Force"
    ))
}

#[cfg(not(target_os = "windows"))]
pub fn copy_file(source: &Path, target: &Path) -> Result<(), String> {
    let _ = (source, target);
    Err("elevation is only supported on Windows".to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn staged_temp_files_are_unpredictable_and_distinct() {
        let a = stage_temp_config("kiseki-test-", "a = 1\n").expect("stage a");
        let b = stage_temp_config("kiseki-test-", "a = 1\n").expect("stage b");
        assert_ne!(a.as_os_str(), b.as_os_str());
        for tmp in [&a, &b] {
            let name = tmp
                .file_name()
                .expect("file name")
                .to_string_lossy()
                .into_owned();
            assert!(name.starts_with("kiseki-test-"), "name: {name}");
            assert!(name.ends_with(".toml"), "name: {name}");
            // A regular file we created, never a symlink.
            let meta = std::fs::symlink_metadata(tmp).expect("metadata");
            assert!(meta.is_file() && !meta.file_type().is_symlink());
        }
        let body = std::fs::read(&a).expect("read staged");
        let body = body.strip_prefix(&[0xEF, 0xBB, 0xBF][..]).unwrap_or(&body);
        assert_eq!(body, b"a = 1\n");
        // Dropping the TempPath removes the file.
        let path = a.to_path_buf();
        drop(a);
        assert!(!path.exists());
    }

    #[test]
    fn staged_config_strips_leading_bom_like_write_config_str() {
        let tmp = stage_temp_config("kiseki-test-", "\u{feff}a = 1\n")
            .expect("stage");
        let body = std::fs::read(&tmp).expect("read staged");
        let body = body.strip_prefix(&[0xEF, 0xBB, 0xBF][..]).unwrap_or(&body);
        assert_eq!(body, b"a = 1\n", "exactly one BOM, on Windows only");
    }
}

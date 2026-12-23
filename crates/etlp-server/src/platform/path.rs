//! Cross-platform path utilities: folder opening, media launch, and
//! Windows ↔ WSL path conversion.

use std::path::Path;
use std::process::Command;

use tracing::{info, warn};

/// Build the file-manager command for `path` (program, args).
///
/// macOS explicitly targets Finder so a bundle directory is shown as a
/// folder instead of launching the application it contains.
fn open_folder_command(path: &str) -> (&'static str, Vec<String>) {
    #[cfg(target_os = "macos")]
    {
        ("open", vec!["-a".into(), "Finder".into(), path.into()])
    }
    #[cfg(target_os = "windows")]
    {
        ("explorer", vec![normalize_windows_path(path)])
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        ("xdg-open", vec![path.into()])
    }
}

/// Open `path` in the platform's default file manager.
pub fn open_folder(path: &str) -> std::io::Result<()> {
    info!("open_folder: {path:?}");
    #[cfg(test)]
    {
        let _ = open_folder_command(path);
        Ok(())
    }
    #[cfg(not(test))]
    {
        let (program, args) = open_folder_command(path);
        Command::new(program).args(&args).spawn()?;
        Ok(())
    }
}

/// Build the player command for `file_path`, or `None` to shell-open it
/// when no player binary is configured.
fn open_media_file_command<'a>(
    file_path: &str,
    player_path: &'a str,
) -> Option<(&'a str, Vec<String>)> {
    if player_path.is_empty() {
        None
    } else {
        Some((player_path, vec![file_path.into()]))
    }
}

/// Launch `file_path` with the given player binary (or shell-open it).
///
/// Falls back to shell-open if `player_path` is empty. The media path is
/// validated here as defense in depth, not only at the route layer.
pub fn open_media_file(
    file_path: &str,
    player_path: &str,
) -> std::io::Result<()> {
    info!("open_media_file: {file_path:?} player={player_path:?}");
    #[cfg(windows)]
    etlp_player::executable::validate_windows_media_path(file_path)?;
    #[cfg(not(windows))]
    etlp_player::executable::validate_media_path(file_path)?;
    #[cfg(test)]
    {
        let _ = open_media_file_command(file_path, player_path);
        Ok(())
    }
    #[cfg(not(test))]
    {
        match open_media_file_command(file_path, player_path) {
            Some((program, args)) => {
                Command::new(program).args(&args).spawn()?;
                Ok(())
            }
            None => open_folder(file_path),
        }
    }
}

/// Open `url` in the platform's default web browser.
///
/// Used to surface OAuth authorization pages (Trakt) and the bgm.tv token
/// regeneration page when a sync token is missing or expired. Failures are
/// returned to the caller, which typically just logs them — opening a browser
/// is best-effort.
pub fn open_url(url: &str) -> std::io::Result<()> {
    info!("open_url: {url:?}");
    #[cfg(target_os = "macos")]
    {
        Command::new("open").arg(url).spawn()?;
    }
    #[cfg(target_os = "windows")]
    {
        // `explorer <url>` hands the URL to the default browser. `cmd /C start`
        // would also work but spawns an extra shell.
        Command::new("explorer").arg(url).spawn()?;
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        Command::new("xdg-open").arg(url).spawn()?;
    }
    Ok(())
}

/// Convert a WSL path (`/mnt/c/…`) to its Windows equivalent (`C:\…`).
///
/// Returns the original string unchanged if it does not start with `/mnt/`.
#[must_use]
pub fn wsl_to_windows(path: &str) -> String {
    let Some(rest) = path.strip_prefix("/mnt/") else {
        return path.to_owned();
    };
    let mut chars = rest.chars();
    let Some(drive) = chars.next() else {
        return path.to_owned();
    };
    let tail = chars.as_str().replace('/', "\\");
    format!("{}:{}", drive.to_ascii_uppercase(), tail)
}

/// Convert a Windows path (`C:\…`) to its WSL equivalent (`/mnt/c/…`).
///
/// Returns the original string unchanged if it does not look like a Windows
/// drive-letter path.
#[must_use]
pub fn windows_to_wsl(path: &str) -> String {
    if path.len() >= 2
        && path.chars().next().is_some_and(|c| c.is_ascii_alphabetic())
        && path.get(1..2) == Some(":")
    {
        let drive = path.chars().next().unwrap_or('c').to_ascii_lowercase();
        let tail = path.get(2..).unwrap_or("").replace('\\', "/");
        format!("/mnt/{drive}{tail}")
    } else {
        path.to_owned()
    }
}

#[cfg(any(target_os = "windows", test))]
fn normalize_windows_path(path: &str) -> String {
    path.replace('/', "\\")
}

/// Log a warning if the path does not exist.
pub fn warn_if_not_exists(path: &str) {
    if !Path::new(path).exists() {
        warn!("path does not exist: {path:?}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wsl_to_windows_converts_mnt_paths() {
        assert_eq!(wsl_to_windows("/mnt/c/Users/foo"), "C:\\Users\\foo");
        assert_eq!(
            wsl_to_windows("/mnt/d/media/film.mkv"),
            "D:\\media\\film.mkv"
        );
    }

    #[test]
    fn wsl_to_windows_leaves_non_mnt_unchanged() {
        assert_eq!(wsl_to_windows("/home/user/file"), "/home/user/file");
        assert_eq!(wsl_to_windows("/mnt/"), "/mnt/");
    }

    #[test]
    fn windows_to_wsl_converts_drive_paths() {
        assert_eq!(windows_to_wsl("C:\\Users\\foo"), "/mnt/c/Users/foo");
        assert_eq!(windows_to_wsl("D:\\media"), "/mnt/d/media");
    }

    #[test]
    fn windows_to_wsl_leaves_unix_unchanged() {
        assert_eq!(windows_to_wsl("/home/user"), "/home/user");
        assert_eq!(windows_to_wsl("relative/path"), "relative/path");
    }

    #[test]
    fn normalize_windows_path_replaces_forward_slashes() {
        assert_eq!(normalize_windows_path("E:/movie/dir"), "E:\\movie\\dir");
        assert_eq!(normalize_windows_path("//nas/media"), "\\\\nas\\media");
        assert_eq!(
            normalize_windows_path("E:\\already\\win"),
            "E:\\already\\win"
        );
    }

    #[test]
    fn open_folder_command_targets_file_manager() {
        let (program, args) = open_folder_command("/tmp/media");
        #[cfg(target_os = "macos")]
        assert_eq!(
            (program, args),
            (
                "open",
                vec!["-a".into(), "Finder".into(), "/tmp/media".into()]
            )
        );
        #[cfg(target_os = "windows")]
        assert_eq!((program, args), ("explorer", vec![r"\tmp\media".into()]));
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        assert_eq!((program, args), ("xdg-open", vec!["/tmp/media".into()]));
    }

    #[test]
    fn open_media_file_command_and_validation() {
        assert_eq!(
            open_media_file_command("/tmp/ep1.mkv", "/usr/bin/mpv"),
            Some(("/usr/bin/mpv", vec!["/tmp/ep1.mkv".into()]))
        );
        assert_eq!(open_media_file_command("/tmp/ep1.mkv", ""), None);
        assert!(
            open_media_file("--script=/tmp/evil.lua", "/usr/bin/mpv").is_err()
        );
        assert!(
            open_media_file(":sub-file=/tmp/evil.srt", "/usr/bin/mpv").is_err()
        );
        #[cfg(windows)]
        let media_path = r"C:\tmp\ep1.mkv";
        #[cfg(not(windows))]
        let media_path = "/tmp/ep1.mkv";
        assert!(open_media_file(media_path, "/usr/bin/mpv").is_ok());
    }
}

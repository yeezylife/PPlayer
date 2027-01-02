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

#[cfg(any(target_os = "windows", test))]
fn quote_ps_string(value: &str) -> String {
    format!("'{}'", value.replace('\'', "''"))
}

/// Wrap an elevated (inner) script so every failure is a
/// non-zero exit, never a false success.
///
/// PowerShell cmdlet errors are non-terminating by default:
/// a failed `Remove-Item`/`Copy-Item`/`New-Item` prints to
/// the hidden window and the process still exits 0, which
/// callers read as "cache freed" / "config saved". Pinning
/// `$ErrorActionPreference = 'Stop'` centrally — here, not
/// per call site — makes every elevated channel fail closed,
/// and the `try`/`catch` converts even a terminating error
/// that PowerShell would otherwise report with exit 0 (a
/// bare `throw` in `-Command` does exit 1, but an error
/// record surfacing as the last statement need not) into an
/// explicit `exit 1`. An inner `exit 0` (missing delete
/// root) still exits 0 from inside the `try`.
#[cfg(any(target_os = "windows", test))]
fn elevated_inner_script(script: &str) -> String {
    format!(
        "$ErrorActionPreference = 'Stop'; \
         try {{ {script} }} catch {{ exit 1 }}"
    )
}

/// Build the outer (unelevated) script that requests UAC
/// elevation for `script` and forwards the inner exit code.
///
/// `Start-Process -Verb RunAs` failing — above all the user
/// declining the UAC prompt — is a *non-terminating* error
/// by default: `$p` stays `$null`, and the old bare
/// `exit $p.ExitCode` became `exit $null`, which PowerShell
/// treats as exit 0. Every elevated caller (cache clear,
/// config save, log truncate, …) then reported success for
/// an operation that never ran. `-ErrorAction Stop` plus
/// `try`/`catch` makes a declined prompt exit 1 with the
/// reason on stderr, and the explicit `$null` checks close
/// the same hole if `Start-Process` ever returns without a
/// process or exit code despite `-Wait -PassThru`.
#[cfg(any(target_os = "windows", test))]
fn elevated_outer_script(script: &str) -> String {
    format!(
        "try {{ \
         $p = Start-Process -Verb RunAs -WindowStyle Hidden -Wait \
         -PassThru -ErrorAction Stop -FilePath powershell.exe \
         -ArgumentList @('-NoLogo','-NoProfile','-NonInteractive',\
         '-ExecutionPolicy','Bypass','-WindowStyle','Hidden',\
         '-Command', {}) \
         }} catch {{ \
         [Console]::Error.WriteLine($_.Exception.Message); exit 1 \
         }}; \
         if ($null -eq $p -or $null -eq $p.ExitCode) {{ \
         [Console]::Error.WriteLine(\
         'elevation request returned no process'); exit 1 \
         }}; \
         exit $p.ExitCode",
        quote_ps_string(&elevated_inner_script(script))
    )
}

/// The elevated process starts in a system directory, not
/// the caller's working directory, so a relative path would
/// silently act on the wrong location and still report
/// success. Refuse it before prompting, as `remove_dir_all`
/// already did for the delete channel.
#[cfg(any(target_os = "windows", test))]
fn require_absolute(path: &Path) -> Result<(), String> {
    if path.is_absolute() {
        Ok(())
    } else {
        Err(format!(
            "refusing elevated operation on relative path {}",
            path.display()
        ))
    }
}

#[cfg(target_os = "windows")]
fn run_powershell_elevated(script: &str) -> Result<(), String> {
    const CREATE_NO_WINDOW: u32 = 0x08000000;
    let output = std::process::Command::new("powershell.exe")
        .args([
            "-NoProfile",
            "-ExecutionPolicy",
            "Bypass",
            "-Command",
            &elevated_outer_script(script),
        ])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|e| format!("request elevation: {e}"))?;

    if output.status.success() {
        Ok(())
    } else {
        // The outer script writes the elevation failure
        // itself (e.g. the UAC prompt was declined) to
        // stderr; inner failures stay behind the hidden
        // window and surface as their exit code only.
        let detail = String::from_utf8_lossy(&output.stderr);
        let detail = detail.trim();
        let code = output.status.code().unwrap_or(-1);
        if detail.is_empty() {
            Err(format!("elevated operation failed with code {code}"))
        } else {
            Err(format!(
                "elevated operation failed with code {code}: {detail}"
            ))
        }
    }
}

#[cfg(target_os = "windows")]
pub fn truncate_file(path: &Path) -> Result<(), String> {
    require_absolute(path)?;
    let target = quote_ps_string(&path.to_string_lossy());
    // A missing log is already clear (success); anything else
    // that stops the truncate — a directory at the path, a
    // sharing violation — must fail, not fall through the old
    // `Test-Path` guard into a silent exit 0.
    run_powershell_elevated(&format!(
        "try {{ \
         $fs = [System.IO.File]::Open({target}, 'Open', 'Write', 'ReadWrite'); \
         try {{ $fs.SetLength(0) }} finally {{ $fs.Dispose() }} \
         }} catch [System.IO.FileNotFoundException] {{ }} \
         catch [System.IO.DirectoryNotFoundException] {{ }}"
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
    require_absolute(path)?;
    let target = quote_ps_string(&path.to_string_lossy());
    // Missing is success (the file is gone either way, even
    // if it vanished after a `Test-Path` check); a removal
    // that actually fails must exit non-zero via the central
    // `Stop` wrapper instead of counting as freed/saved.
    run_powershell_elevated(&format!(
        "try {{ Remove-Item -LiteralPath {target} -Force }} \
         catch [System.Management.Automation.ItemNotFoundException] {{ }}"
    ))
}

#[cfg(not(target_os = "windows"))]
pub fn remove_file(path: &Path) -> Result<(), String> {
    let _ = path;
    Err("elevation is only supported on Windows".to_owned())
}

#[cfg(target_os = "windows")]
fn create_dir_all_elevated(path: &Path) -> Result<(), String> {
    require_absolute(path)?;
    let target = quote_ps_string(&path.to_string_lossy());
    // `CreateDirectory` is literal (no wildcard expansion of
    // bracketed path segments, unlike `New-Item -Path`),
    // creates the whole chain, is a no-op for an existing
    // directory, and throws when a file sits at the path.
    run_powershell_elevated(&format!(
        "[System.IO.Directory]::CreateDirectory({target}) | Out-Null"
    ))
}

#[cfg(not(target_os = "windows"))]
fn create_dir_all_elevated(path: &Path) -> Result<(), String> {
    let _ = path;
    Err("elevation is only supported on Windows".to_owned())
}

/// Build the elevated recursive-delete script for `path`.
///
/// The caller's reparse-point check runs *before* the UAC
/// prompt, so it cannot be the safety boundary: during the
/// prompt delay the tree (or the root itself) could be swapped
/// for a junction, and a plain `Remove-Item -Recurse` in the
/// elevated process would then delete the junction target's
/// contents with admin rights. The elevated script therefore
/// revalidates everything itself, immediately before deleting:
///
/// * the root must exist (missing is success, as before), be a
///   plain directory, and not be a filesystem/UNC-share root;
/// * a pre-scan enumerates the whole tree without following
///   reparse points (each directory's ancestor chain back to
///   the root is rechecked before it is enumerated) and aborts
///   before deleting anything if any entry is a reparse point
///   or cannot be enumerated/classified;
/// * deletion is item-by-item, deepest first, never
///   `-Recurse`: every item's full ancestor chain is rechecked
///   for reparse points immediately before its own removal
///   (so a directory swapped for a junction mid-delete aborts
///   before anything beneath the swapped path is touched),
///   its shape must be unchanged, and a directory must be
///   empty at delete time.
///
/// Any abort exits non-zero and surfaces as an error to the
/// caller. The residual window is the path-based one between
/// an item's final chain check and its single `Remove-Item`;
/// closing that would need handle-relative deletion, which
/// PowerShell cannot express.
///
/// The script is a single line with no double-quote characters:
/// it travels through `Start-Process -ArgumentList`, whose
/// quoting of embedded double quotes/newlines is unreliable.
#[cfg(any(target_os = "windows", test))]
fn remove_dir_all_script(path: &Path) -> String {
    const SCRIPT: &str = concat!(
        r"$ErrorActionPreference = 'Stop'; ",
        r"$root = [System.IO.Path]::GetFullPath({target}); ",
        r"if ($root.Length -gt 3) { $root = $root.TrimEnd([char]'\') }; ",
        r"if ($root -match '^[A-Za-z]:\\?$' -or $root -match '^\\\\[^\\]+\\[^\\]+\\?$') { throw 'refusing to delete a filesystem root' }; ",
        r"function Assert-PlainChain([string]$Path) { ",
        r"if (-not $Path.Equals($root, [System.StringComparison]::OrdinalIgnoreCase) -and -not $Path.StartsWith($root + '\', [System.StringComparison]::OrdinalIgnoreCase)) { throw ('path escapes delete root: ' + $Path) }; ",
        r"$p = $Path; $leaf = $null; ",
        r"while ($true) { ",
        r"$item = Get-Item -LiteralPath $p -Force; ",
        r"if ($null -eq $leaf) { $leaf = $item }; ",
        r"if (($item.Attributes -band [System.IO.FileAttributes]::ReparsePoint) -ne 0) { throw ('reparse point in delete path: ' + $p) }; ",
        r"if ($p.Equals($root, [System.StringComparison]::OrdinalIgnoreCase)) { break }; ",
        r"$p = [System.IO.Path]::GetDirectoryName($p); ",
        r"if ([string]::IsNullOrEmpty($p)) { throw ('path escapes delete root: ' + $Path) } ",
        r"}; ",
        r"return $leaf ",
        r"}; ",
        // Only a genuinely vanished item reads as $null: any
        // other probe failure (ACL, long path, ...) is a
        // terminating error, never false success. Probes that
        // swallow every error conflated the two, so an
        // unreadable root/entry exited 0 and the cache clear
        // counted bytes it never freed.
        r"function Get-ItemOrNull([string]$Path) { try { return Get-Item -LiteralPath $Path -Force } catch [System.Management.Automation.ItemNotFoundException] { return $null } }; ",
        r"$rootItem = Get-ItemOrNull $root; if ($null -eq $rootItem) { exit 0 }; ",
        r"if (($rootItem.Attributes -band [System.IO.FileAttributes]::ReparsePoint) -ne 0) { throw ('delete root is a reparse point: ' + $root) }; ",
        r"if (-not $rootItem.PSIsContainer) { throw ('delete root is not a directory: ' + $root) }; ",
        r"$items = New-Object 'System.Collections.Generic.List[object]'; ",
        r"$stack = New-Object 'System.Collections.Generic.Stack[string]'; ",
        r"$stack.Push($root); ",
        r"while ($stack.Count -gt 0) { ",
        r"$dir = $stack.Pop(); ",
        r"Assert-PlainChain $dir | Out-Null; ",
        r"foreach ($child in @(Get-ChildItem -LiteralPath $dir -Force)) { ",
        r"if (($child.Attributes -band [System.IO.FileAttributes]::ReparsePoint) -ne 0) { throw ('reparse point under delete root: ' + $child.FullName) }; ",
        r"$items.Add($child); ",
        r"if ($child.PSIsContainer) { $stack.Push($child.FullName) } ",
        r"} ",
        r"}; ",
        r"foreach ($entry in @($items | Sort-Object { $_.FullName.Length } -Descending)) { ",
        r"$probe = Get-ItemOrNull $entry.FullName; ",
        r"if ($null -eq $probe) { continue }; ",
        r"$current = Assert-PlainChain $entry.FullName; ",
        r"if ($current.PSIsContainer -ne $entry.PSIsContainer) { throw ('entry changed shape during delete: ' + $entry.FullName) }; ",
        r"if ($current.PSIsContainer -and @(Get-ChildItem -LiteralPath $entry.FullName -Force).Count -gt 0) { throw ('directory not empty at delete time: ' + $entry.FullName) }; ",
        r"Remove-Item -LiteralPath $entry.FullName -Force ",
        r"}; ",
        r"$probe = Get-ItemOrNull $root; ",
        r"if ($null -ne $probe) { ",
        r"$current = Assert-PlainChain $root; ",
        r"if (-not $current.PSIsContainer) { throw ('delete root changed shape during delete: ' + $root) }; ",
        r"if (@(Get-ChildItem -LiteralPath $root -Force).Count -gt 0) { throw ('delete root not empty at delete time: ' + $root) }; ",
        r"Remove-Item -LiteralPath $root -Force ",
        r"}",
    );
    SCRIPT.replace("{target}", &quote_ps_string(&path.to_string_lossy()))
}

#[cfg(target_os = "windows")]
pub fn remove_dir_all(path: &Path) -> Result<(), String> {
    require_absolute(path)?;
    run_powershell_elevated(&remove_dir_all_script(path))
}

#[cfg(not(target_os = "windows"))]
pub fn remove_dir_all(path: &Path) -> Result<(), String> {
    let _ = path;
    Err("elevation is only supported on Windows".to_owned())
}

#[cfg(target_os = "windows")]
pub fn copy_file(source: &Path, target: &Path) -> Result<(), String> {
    require_absolute(source)?;
    require_absolute(target)?;
    let source = quote_ps_string(&source.to_string_lossy());
    let target = quote_ps_string(&target.to_string_lossy());
    // Config saves ride on this copy, so success must mean
    // the bytes landed at the target: refuse a directory
    // source/target (`Copy-Item` would otherwise copy into
    // or as a directory and still exit 0), create the parent
    // literally, and verify the copied length matches.
    run_powershell_elevated(&format!(
        "if (-not (Test-Path -LiteralPath {source} -PathType Leaf)) {{ \
         throw 'elevated copy source is not a file' }}; \
         if (Test-Path -LiteralPath {target} -PathType Container) {{ \
         throw 'elevated copy target is a directory' }}; \
         $parent = Split-Path -LiteralPath {target}; \
         if ($parent) {{ \
         [System.IO.Directory]::CreateDirectory($parent) | Out-Null }}; \
         Copy-Item -LiteralPath {source} -Destination {target} -Force; \
         if ((Get-Item -LiteralPath {target} -Force).Length -ne \
         (Get-Item -LiteralPath {source} -Force).Length) {{ \
         throw 'elevated copy length mismatch' }}"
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
    fn elevated_remove_dir_all_revalidates_reparse_inside_elevated_process() {
        // The pre-UAC check in the caller cannot be the safety
        // boundary (junction swap during the prompt), so the
        // elevated script itself must recheck and abort. Pin
        // the invariants a regression to a plain recursive
        // delete would break; the script only executes on
        // Windows, so these are structural pins, not a run.
        let script = remove_dir_all_script(Path::new(r"C:\cache\sub dir"));
        // Never a recursive delete that could traverse a link.
        assert!(!script.contains("-Recurse"), "{script}");
        // Reparse checks: root, every scanned child, and the
        // ancestor-chain helper used before enumeration, before
        // each item removal, and before the root removal
        // (definition + 3 call sites).
        assert!(script.contains("FileAttributes]::ReparsePoint"));
        assert!(script.contains("delete root is a reparse point"));
        assert!(script.contains("reparse point under delete root"));
        assert_eq!(script.matches("Assert-PlainChain").count(), 4);
        // Aborts are terminating errors (non-zero exit), and a
        // genuinely missing root stays success.
        assert!(script.contains("$ErrorActionPreference = 'Stop'"));
        assert!(script.contains("ItemNotFoundException] { return $null }"));
        assert!(script.contains("if ($null -eq $rootItem) { exit 0 }"));
        // Every disappearance probe (root, each entry, final
        // root) goes through the ItemNotFound-only helper; a
        // probe swallowing every error would read an
        // ACL/long-path failure as "already gone" and exit 0
        // (false success, freed bytes never freed).
        assert_eq!(script.matches("Get-ItemOrNull").count(), 4);
        assert!(!script.contains("SilentlyContinue"), "{script}");
        // Filesystem roots are refused outright, directories
        // must be empty at delete time (no prompt, no recurse
        // into entries that appeared after the scan).
        assert!(script.contains("refusing to delete a filesystem root"));
        assert!(script.contains("not empty at delete time"));
        // Transport invariant: one line, no double quotes, so
        // Start-Process -ArgumentList quoting cannot mangle it.
        assert!(!script.contains('"'), "{script}");
        assert!(!script.contains('\n'), "{script}");
        // The target is embedded as a quoted literal path.
        assert!(script.contains(r"GetFullPath('C:\cache\sub dir')"));
    }

    #[test]
    fn elevated_remove_dir_all_script_quotes_single_quotes_in_path() {
        let script = remove_dir_all_script(Path::new(r"C:\it's\cache"));
        assert!(script.contains(r"GetFullPath('C:\it''s\cache')"));
        assert!(!script.contains("{target}"));
    }

    #[test]
    fn elevated_outer_script_fails_closed_when_uac_is_declined() {
        // Regression pin (P2-1): a declined UAC prompt makes
        // `Start-Process -Verb RunAs` raise a non-terminating
        // error, leaving `$p` null; the old bare
        // `exit $p.ExitCode` then exited 0 and every caller
        // (cache clear, config save) reported false success.
        let outer = elevated_outer_script("Remove-Item -LiteralPath 'C:\\x'");
        // The elevation request itself is terminating and
        // caught, exiting non-zero with the reason on stderr.
        assert!(outer.contains("-ErrorAction Stop"), "{outer}");
        assert!(outer.starts_with("try { $p = Start-Process"), "{outer}");
        assert!(
            outer.contains(
                "catch { [Console]::Error.WriteLine($_.Exception.Message); exit 1 }"
            ),
            "{outer}"
        );
        // A returned-but-empty process/exit code is also a
        // failure, checked before the exit code is forwarded.
        let null_check = outer
            .find("if ($null -eq $p -or $null -eq $p.ExitCode)")
            .expect("null check present");
        let forward =
            outer.find("exit $p.ExitCode").expect("exit code forwarded");
        assert!(null_check < forward, "{outer}");
        // Two outer `exit 1`s (declined prompt, empty
        // process) plus the inner wrapper's own.
        assert_eq!(outer.matches("exit 1").count(), 3, "{outer}");
        // The inner script travels quoted, wrapped fail-closed.
        assert!(outer.contains("'-Command', '"), "{outer}");
        assert!(
            outer.contains("$ErrorActionPreference = ''Stop''"),
            "{outer}"
        );
    }

    #[test]
    fn elevated_inner_script_makes_cmdlet_errors_terminating() {
        // Every channel's script is wrapped centrally, so a
        // non-terminating cmdlet error (failed Remove-Item /
        // Copy-Item in the hidden window) can no longer exit
        // 0. The wrapper adds no double quotes or newlines,
        // keeping the Start-Process -ArgumentList transport
        // invariant the delete script already relies on.
        let inner = elevated_inner_script(
            "Copy-Item -LiteralPath 'a' -Destination 'b'",
        );
        assert_eq!(
            inner,
            "$ErrorActionPreference = 'Stop'; try { \
             Copy-Item -LiteralPath 'a' -Destination 'b' } \
             catch { exit 1 }"
        );
        assert!(!inner.contains('"'), "{inner}");
        assert!(!inner.contains('\n'), "{inner}");
    }

    #[test]
    fn every_elevated_channel_routes_through_the_fail_closed_wrapper() {
        // Wiring pin: truncate, remove_file,
        // create_dir_all_elevated, remove_dir_all, and
        // copy_file are the five elevated channels; each must
        // go through `run_powershell_elevated` (definition +
        // 5 call sites), the sole constructor of the outer
        // script. A channel spawning powershell directly
        // would bypass the UAC-decline fix and turn this red.
        let src = include_str!("elevated_fs.rs");
        let prod = src.split("#[cfg(test)]").next().unwrap();
        assert_eq!(
            prod.matches("run_powershell_elevated(").count(),
            6,
            "expected definition + five channel call sites"
        );
        assert_eq!(prod.matches("elevated_outer_script(").count(), 2);
        assert_eq!(prod.matches("Command::new(\"powershell.exe\")").count(), 1);
    }

    #[test]
    fn elevated_operations_refuse_relative_paths() {
        // The elevated process does not inherit the caller's
        // working directory; a relative path would act on a
        // system directory and still report success.
        assert!(require_absolute(Path::new("config.toml")).is_err());
        assert!(require_absolute(Path::new("sub/dir")).is_err());
        #[cfg(unix)]
        assert!(require_absolute(Path::new("/tmp/config.toml")).is_ok());
        #[cfg(windows)]
        assert!(require_absolute(Path::new(r"C:\config.toml")).is_ok());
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

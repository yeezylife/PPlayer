//! In-place TOML field patching using `toml_edit`.
//!
//! Reads the file, modifies only the requested key, and writes it back —
//! preserving all other keys, comments, and whitespace.

use std::path::Path;

fn write_config_str(path: &Path, content: &str) -> Result<(), String> {
    match etlp_config::write_config_str(path, content) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
            // Unpredictable O_EXCL staging file: a symlink
            // pre-placed at the old pid-derived name would have
            // redirected the config write onto its target.
            let tmp =
                crate::elevated_fs::stage_temp_config("etlp-config-", content)
                    .map_err(|e| format!("write temp config: {e}"))?;
            crate::elevated_fs::copy_file(&tmp, path)
                .map_err(|e| format!("write config with elevation: {e}"))
        }
        Err(e) => Err(format!("write config: {e}")),
    }
}

/// Patch a single field in a TOML config file without touching any other keys.
///
/// * `path`    – path to the `.toml` file (created if absent)
/// * `section` – top-level table name, e.g. `"emby"` or `"dev"`
/// * `key`     – key within that table
/// * `value`   – new value as a `serde_json::Value`; `Null` removes the key
pub fn patch_field(
    path: &Path,
    section: &str,
    key: &str,
    value: &serde_json::Value,
) -> Result<(), String> {
    // Local deviation (config-writer closure): only a genuinely
    // absent file starts from an empty document. `path.exists()` is
    // also false on permission errors, which would silently discard
    // every existing key and overwrite the file with just this patch.
    // Regular-file read (non-regular-file closure): patching runs
    // under the config lock, so a FIFO at the config path must
    // error here, not block the open forever. `NotFound` still
    // means genuinely absent and starts from an empty document.
    let content = match etlp_core::read_regular_file_to_string(path) {
        Ok(c) => c,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(format!("read config: {e}")),
    };
    if !content.is_empty() {
        // Refuse to edit a file the app itself cannot parse: a hand-edited
        // typo elsewhere must be surfaced, never silently rewritten.
        etlp_config::Config::parse_toml(&content, path)
            .map_err(|e| format!("parse config: {e}"))?;
    }

    let mut doc = content
        .parse::<toml_edit::DocumentMut>()
        .map_err(|e| format!("parse toml: {e}"))?;

    // Ensure the section table exists.
    if !doc.contains_key(section) {
        let mut tbl = toml_edit::Table::new();
        tbl.set_implicit(true);
        doc.insert(section, toml_edit::Item::Table(tbl));
    }

    let tbl = doc[section]
        .as_table_mut()
        .ok_or_else(|| format!("[{section}] is not a table"))?;

    match json_to_toml_item(value) {
        Ok(Some(item)) => set_value_preserving_decor(tbl, key, item)?,
        Ok(None) => {
            tbl.remove(key);
        }
        Err(e) => return Err(e),
    }

    // Local deviation from upstream: validate the patched document as a
    // full Config before persisting, so a type/enum-invalid value is
    // rejected with the live file (and running state) untouched instead
    // of being written first and only failing the subsequent reload.
    let patched = doc.to_string();
    etlp_config::Config::parse_toml(&patched, path)
        .map_err(|e| format!("patched config is invalid, not saved: {e}"))?;

    // Write with platform-appropriate encoding (UTF-8 BOM on Windows) so the
    // file renders correctly in native editors; creates parent dirs as needed.
    write_config_str(path, &patched)
}

/// Set `key` to `item` while preserving any existing formatting.
///
/// `toml_edit::Table::insert` replaces the whole entry, discarding the key's
/// leading comment and the value's inline trailing comment. To keep a
/// hand-edited file intact we instead overwrite only the leaf value when the
/// key already exists, copying the previous value's decoration (whitespace and
/// inline comments) onto the new one. The key node itself is untouched, so its
/// own leading comment survives. Brand-new keys are appended normally.
fn set_value_preserving_decor(
    tbl: &mut toml_edit::Table,
    key: &str,
    item: toml_edit::Item,
) -> Result<(), String> {
    let Some(existing) = tbl.get_mut(key) else {
        tbl.insert(key, item);
        return Ok(());
    };

    let new_value = item
        .into_value()
        .map_err(|_| format!("value for `{key}` is not a scalar or array"))?;

    if let Some(old_value) = existing.as_value_mut() {
        let mut new_value = new_value;
        // Carry over the original spacing and inline comment.
        *new_value.decor_mut() = old_value.decor().clone();
        *old_value = new_value;
    } else {
        // The previous entry was a table / array-of-tables, not a leaf value;
        // there is no inline decoration to preserve, so replace it outright.
        *existing = toml_edit::Item::Value(new_value);
    }
    Ok(())
}

fn json_to_toml_item(
    v: &serde_json::Value,
) -> Result<Option<toml_edit::Item>, String> {
    match v {
        serde_json::Value::Null => Ok(None),
        serde_json::Value::Bool(b) => Ok(Some(toml_edit::value(*b))),
        serde_json::Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                Ok(Some(toml_edit::value(i)))
            } else if let Some(f) = n.as_f64() {
                Ok(Some(toml_edit::value(f)))
            } else {
                Err(format!("unrepresentable number: {n}"))
            }
        }
        serde_json::Value::String(s) => Ok(Some(toml_edit::value(s.as_str()))),
        serde_json::Value::Array(arr) => {
            let mut a = toml_edit::Array::new();
            for item in arr {
                match item {
                    serde_json::Value::String(s) => a.push(s.as_str()),
                    serde_json::Value::Number(n) => {
                        if let Some(i) = n.as_i64() {
                            a.push(i);
                        } else if let Some(f) = n.as_f64() {
                            a.push(f);
                        }
                    }
                    serde_json::Value::Bool(b) => a.push(*b),
                    _ => {
                        return Err(
                            "nested objects in arrays not supported".to_owned()
                        );
                    }
                }
            }
            Ok(Some(toml_edit::value(a)))
        }
        serde_json::Value::Object(_) => {
            Err("nested TOML objects not supported via patch_field".to_owned())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn patch_fifo_config_errors_without_blocking() {
        // Patching runs under the config lock: a FIFO at the
        // config path must error promptly, never block the open
        // until a writer appears, and must be left untouched.
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("config.toml");
        let status = std::process::Command::new("mkfifo")
            .arg(&path)
            .status()
            .expect("run mkfifo");
        assert!(status.success(), "mkfifo {}", path.display());

        let patch_path = path.clone();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(patch_field(
                &patch_path,
                "emby",
                "fullscreen",
                &serde_json::Value::Bool(true),
            ));
        });
        let err = rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("patch blocked (FIFO read regression?)")
            .expect_err("FIFO config must not be patched");
        assert!(
            err.contains("not a regular file"),
            "unexpected error: {err}"
        );
        assert!(!path.is_file(), "FIFO must be left in place, not replaced");
    }

    #[test]
    fn patch_creates_and_preserves() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("config.toml");

        // Create initial content.
        std::fs::write(&path, "[emby]\nplayer = \"mpv\"\n").expect("write");

        // Patch a bool field.
        patch_field(
            &path,
            "emby",
            "fullscreen",
            &serde_json::Value::Bool(true),
        )
        .expect("patch bool");
        let content = std::fs::read_to_string(&path).expect("read");
        assert!(content.contains("fullscreen = true"), "bool patch missing");
        assert!(content.contains("player = \"mpv\""), "existing key removed");

        // Patch an array field.
        patch_field(
            &path,
            "dev",
            "version_prefer",
            &serde_json::json!(["VCB", "ANi"]),
        )
        .expect("patch array");
        let content = std::fs::read_to_string(&path).expect("read");
        assert!(content.contains("version_prefer"), "array patch missing");

        // Remove a field with null.
        patch_field(&path, "emby", "fullscreen", &serde_json::Value::Null)
            .expect("patch null");
        let content = std::fs::read_to_string(&path).expect("read");
        assert!(!content.contains("fullscreen"), "null should remove key");
    }

    #[test]
    fn patch_preserves_comments_and_order() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("config.toml");

        let original = "\
# Top-of-file note kept by the user.
[emby]
# which player to launch
player = \"mpv\"  # trailing note
fullscreen = false

# A whole-section comment.
[dev]
log_level = \"info\"
";
        std::fs::write(&path, original).expect("write");

        // Update two existing values.
        patch_field(
            &path,
            "emby",
            "player",
            &serde_json::Value::String("iina".to_owned()),
        )
        .expect("patch player");
        patch_field(
            &path,
            "emby",
            "fullscreen",
            &serde_json::Value::Bool(true),
        )
        .expect("patch fullscreen");

        let content = std::fs::read_to_string(&path).expect("read");

        // Values changed.
        assert!(content.contains("player = \"iina\""));
        assert!(content.contains("fullscreen = true"));
        // Comments survived, both leading and inline.
        assert!(content.contains("# Top-of-file note kept by the user."));
        assert!(content.contains("# which player to launch"));
        assert!(content.contains("# trailing note"));
        assert!(content.contains("# A whole-section comment."));
        // Section order is unchanged: [emby] still precedes [dev].
        let emby_at = content.find("[emby]").expect("emby present");
        let dev_at = content.find("[dev]").expect("dev present");
        assert!(emby_at < dev_at, "section order changed");
    }

    #[test]
    fn patch_rejects_invalid_value_without_touching_file() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("config.toml");
        let original = "[server]\nlisten_port = 58000\n";
        std::fs::write(&path, original).expect("write");

        // Wrong type for a numeric field and an unknown enum variant are
        // both valid TOML but invalid Config; neither may be persisted.
        for (section, key, value) in [
            (
                "server",
                "listen_port",
                serde_json::Value::String("abc".to_owned()),
            ),
            (
                "gui",
                "sync_notify_mode",
                serde_json::Value::String("loud".to_owned()),
            ),
        ] {
            let err = patch_field(&path, section, key, &value)
                .expect_err("invalid patch must be rejected");
            assert!(err.contains("not saved"), "unexpected error: {err}");
            assert_eq!(
                std::fs::read_to_string(&path).expect("read"),
                original,
                "rejected patch must leave the file untouched"
            );
        }
    }

    #[test]
    fn patch_errors_instead_of_discarding_unreadable_config() {
        // A directory at the config path is unreadable as a file but
        // is not "absent": patching must error, not start empty and
        // overwrite. (Invalid UTF-8 exercises the same branch.)
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("config.toml");
        std::fs::write(&path, b"[emby]\nplayer = \"\xff\"\n")
            .expect("write unreadable");
        let err = patch_field(
            &path,
            "emby",
            "fullscreen",
            &serde_json::Value::Bool(true),
        )
        .expect_err("unreadable config must not be patched over");
        assert!(err.contains("read config"), "unexpected: {err}");
        assert_eq!(
            std::fs::read(&path).expect("read preserved"),
            b"[emby]\nplayer = \"\xff\"\n"
        );
    }

    #[test]
    fn patch_gui_fields() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("config.toml");
        std::fs::write(&path, "[gui]\nsilent_start = false\n").expect("write");

        patch_field(
            &path,
            "gui",
            "silent_start",
            &serde_json::Value::Bool(true),
        )
        .expect("patch silent_start");
        patch_field(
            &path,
            "gui",
            "check_update",
            &serde_json::Value::Bool(true),
        )
        .expect("patch check_update");

        let content = std::fs::read_to_string(&path).expect("read");
        assert!(content.contains("silent_start = true"));
        assert!(content.contains("check_update = true"));
    }

    #[test]
    fn patch_refuses_unparseable_config_and_preserves_file() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("config.toml");
        // Syntactically valid TOML but semantically invalid for `Config`.
        let broken = "[server]\nlisten_port = \"not-a-number\"\n";
        std::fs::write(&path, broken).expect("write broken config");

        let err = patch_field(
            &path,
            "dev",
            "log_level",
            &serde_json::Value::String("info".to_owned()),
        )
        .expect_err("unparseable config must be rejected");
        assert!(err.contains("parse config"), "unexpected error: {err}");
        assert_eq!(
            std::fs::read_to_string(&path).expect("read config"),
            broken,
            "broken config must remain untouched"
        );
    }

    #[test]
    fn patch_creates_file_when_absent() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("new.toml");
        patch_field(
            &path,
            "emby",
            "player",
            &serde_json::Value::String("iina".to_owned()),
        )
        .expect("patch on new file");
        let content = std::fs::read_to_string(&path).expect("read");
        assert!(
            content.contains("player = \"iina\""),
            "patch on new file failed"
        );
    }
}

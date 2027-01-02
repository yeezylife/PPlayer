//! In-place TOML field patching using `toml_edit`.
//!
//! Reads the file, modifies only the requested key, and writes it back —
//! preserving all other keys, comments, and whitespace.
//!
//! This module is also the config-write boundary for proxy legality:
//! every patch validates the *resulting* document (see
//! [`validate_enabled_proxy_config`]) before it lands, so no caller —
//! single-field patch, unified proxy save, Trakt credential clear,
//! autostart migration strip — can persist a config whose enabled
//! proxy is illegal, including when a hand edit that landed after the
//! caller's own pre-load is preserved by the patch snapshot.

use std::path::Path;

// The proxy legality rules themselves live in `etlp-config` so
// every adoption path — GUI writes here, the server's per-request
// hot reload, and the CLI — shares one definition; this module
// only re-exports them for its existing callers.
pub(crate) use etlp_config::{
    normalize_proxy_input, validate_enabled_proxy_config,
};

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

/// Atomically replace `path` with `bytes` via a sibling temp file
/// (`create_new`, owner-only on Unix) + `sync_all` + rename. The temp
/// is opened through the regular-file primitive (local deviation:
/// non-regular-file closure), so a FIFO/device pre-placed at the
/// temp name fails fast instead of blocking or being written through.
fn write_file_bytes_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write as _;
    use std::sync::atomic::{AtomicU64, Ordering};

    static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent)?;
    }

    let mut tmp_name = path
        .file_name()
        .map(|n| n.to_os_string())
        .unwrap_or_default();
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    tmp_name.push(format!(".{}.{seq}.tmp", std::process::id()));
    let tmp = path.with_file_name(tmp_name);

    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    // Keep config backups owner-only (0600) on Unix, matching
    // `etlp_config::write_config_str` (`tempfile::NamedTempFile`).
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        opts.mode(0o600);
    }

    {
        let mut file =
            etlp_core::open_regular_file_with_options(&tmp, &mut opts)?;
        if let Err(e) = file.write_all(bytes).and_then(|()| file.sync_all()) {
            drop(file);
            let _ = std::fs::remove_file(&tmp);
            return Err(e);
        }
    }

    if let Err(e) = std::fs::rename(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    Ok(())
}

fn write_config_bytes(path: &Path, bytes: &[u8]) -> Result<(), String> {
    // Follow a symlinked config (local deviation, as in
    // `etlp_config::write_config_str`): the atomic replace must land
    // on the link target, never swap the user's link for a file.
    let target = etlp_config::resolve_config_write_target(path)
        .map_err(|e| format!("resolve config path: {e}"))?;
    let path = target.as_path();
    match write_file_bytes_atomic(path, bytes) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
            // Unpredictable O_EXCL staging file (local deviation,
            // as in `write_config_str`): a symlink pre-placed at a
            // guessed pid-derived name in the shared temp dir must
            // never redirect the elevated copy's source.
            let tmp = crate::elevated_fs::stage_temp_bytes(
                "etlp-config-",
                ".toml",
                bytes,
            )
            .map_err(|e| format!("write temp config: {e}"))?;
            crate::elevated_fs::copy_file(&tmp, path)
                .map_err(|e| format!("write config with elevation: {e}"))
        }
        Err(e) => Err(format!("write config: {e}")),
    }
}

/// Restore a previously captured raw config snapshot verbatim (preserving exact
/// encoding, comments, whitespace, and empty strings).
///
/// Rollback-only: the snapshot is the file's own previous bytes, so it
/// is restored even if it carries an illegal enabled proxy (refusing
/// would strand the half-applied patch instead). Callers must validate
/// before *adopting* the restored bytes into runtime state — the
/// unified-proxy rollback does so through the reload path. This is
/// not a general restore entry point; backup restore validates the
/// backup config before writing (see `restore_config`).
pub fn restore_raw_bytes(path: &Path, raw: &[u8]) -> Result<(), String> {
    write_config_bytes(path, raw)
}

/// Direct occurrences of `section.key` in `doc`, across every
/// shape a hand edit can give the section: a plain, dotted, or
/// inline table holds the key directly; an array of tables
/// (`[[dev]]`) or an array of inline tables
/// (`dev = [{...}, {...}]`) holds it once per element. A scalar
/// or non-table array section holds nothing — the patched
/// values cannot be hiding in it. Nested tables under the key
/// itself (`[dev.proxy_http]`) are one occurrence, as before.
fn section_field_items<'a>(
    doc: &'a toml_edit::DocumentMut,
    section: &str,
    key: &str,
) -> Vec<&'a toml_edit::Item> {
    let Some(item) = doc.get(section) else {
        return Vec::new();
    };
    if let Some(tbl) = item.as_table_like() {
        return tbl.get(key).into_iter().collect();
    }
    if let Some(aot) = item.as_array_of_tables() {
        return aot.iter().filter_map(|tbl| tbl.get(key)).collect();
    }
    if let Some(toml_edit::Value::Array(arr)) = item.as_value() {
        return arr
            .iter()
            .filter_map(|value| value.as_inline_table())
            .filter_map(|tbl| toml_edit::TableLike::get(tbl, key))
            .collect();
    }
    Vec::new()
}

/// Remove every direct occurrence of `section.key` (see
/// [`section_field_items`] for the shapes covered).
fn strip_section_field(
    doc: &mut toml_edit::DocumentMut,
    section: &str,
    key: &str,
) {
    let Some(item) = doc.get_mut(section) else {
        return;
    };
    if let Some(tbl) = item.as_table_like_mut() {
        tbl.remove(key);
    } else if let Some(aot) = item.as_array_of_tables_mut() {
        for tbl in aot.iter_mut() {
            tbl.remove(key);
        }
    } else if let Some(toml_edit::Value::Array(arr)) = item.as_value_mut() {
        for value in arr.iter_mut() {
            if let Some(tbl) = value.as_inline_table_mut() {
                toml_edit::TableLike::remove(tbl, key);
            }
        }
    }
}

/// Apply one field of the inverse rollback patch to the current
/// document: restore `prior`, or remove the key when the
/// snapshot had none.
///
/// Every section shape that can hold the key is inverse-patched
/// in place, preserving the hand edit that produced the shape:
/// plain/dotted/inline tables directly; an array of tables or
/// of inline tables by restoring into the first element and
/// removing the key from the rest (the snapshot held one
/// value, so exactly one occurrence may survive), or removing
/// it from every element. A scalar (or non-table array) section
/// cannot hold the patched key: with no prior value there is
/// nothing to undo and the hand edit stands, but a prior value
/// has nowhere to go, so that is an error and the caller
/// leaves the file untouched rather than clobbering the scalar
/// or claiming a rollback that never landed.
fn apply_inverse_field(
    doc: &mut toml_edit::DocumentMut,
    section: &str,
    key: &str,
    prior: Option<toml_edit::Item>,
) -> Result<(), String> {
    let not_a_table = || {
        format!(
            "[{section}] is not a table; leaving the current file \
             untouched instead of overwriting the concurrent edit"
        )
    };
    match prior {
        Some(item) => {
            if doc.get(section).is_none_or(|item| item.is_none()) {
                let mut tbl = toml_edit::Table::new();
                tbl.set_implicit(true);
                doc.insert(section, toml_edit::Item::Table(tbl));
            }
            let section_item = &mut doc[section];
            if let Some(tbl) = section_item.as_table_like_mut() {
                set_value_preserving_decor(tbl, key, item)
            } else if let Some(aot) = section_item.as_array_of_tables_mut() {
                let mut item = Some(item);
                for tbl in aot.iter_mut() {
                    match item.take() {
                        Some(item) => {
                            set_value_preserving_decor(tbl, key, item)?;
                        }
                        None => {
                            tbl.remove(key);
                        }
                    }
                }
                if item.is_some() {
                    // An array of tables with no elements (not
                    // producible by parsing) has nowhere to
                    // restore into.
                    return Err(not_a_table());
                }
                Ok(())
            } else if let Some(toml_edit::Value::Array(arr)) =
                section_item.as_value_mut()
            {
                let mut item = Some(item);
                for value in arr.iter_mut() {
                    if let Some(tbl) = value.as_inline_table_mut() {
                        match item.take() {
                            Some(item) => {
                                set_value_preserving_decor(tbl, key, item)?;
                            }
                            None => {
                                toml_edit::TableLike::remove(tbl, key);
                            }
                        }
                    }
                }
                if item.is_some() {
                    return Err(not_a_table());
                }
                Ok(())
            } else {
                Err(not_a_table())
            }
        }
        None => {
            strip_section_field(doc, section, key);
            Ok(())
        }
    }
}

/// Whether `item` renders as the same value as `prior`,
/// ignoring decoration (spacing/comments the inverse patch
/// deliberately preserves from the current document).
fn rollback_item_matches(
    item: &toml_edit::Item,
    prior: &toml_edit::Item,
) -> bool {
    let render = |item: &toml_edit::Item| {
        item.clone().into_value().ok().map(|mut value| {
            value.decor_mut().clear();
            value.to_string()
        })
    };
    render(item) == render(prior) && render(item).is_some()
}

/// Roll back a patch of `fields` to the values they held in
/// `snapshot` (the file's bytes captured just before the patch),
/// without clobbering a concurrent hand edit.
///
/// The patch itself preserves hand edits that land before it
/// reads the file, and more can land while the caller validates
/// or reloads the patched config; restoring the whole snapshot
/// on failure silently discarded those edits. Instead, re-read
/// the current file and compare it with the snapshot *outside*
/// the patched fields:
///
/// - No difference outside `fields`: nothing but our own patch
///   (and possibly a hand edit of the very fields being rolled
///   back, which the rollback supersedes either way) landed, so
///   restore the snapshot verbatim, byte for byte.
/// - A difference outside `fields`: a hand edit landed during
///   the save window. Apply only the inverse patch — each field
///   back to its snapshot item, or removed when the snapshot
///   had no such key — onto the current document, preserving
///   the hand edit, its comments, and its formatting. The
///   inverse patch covers every section shape a hand edit can
///   produce (plain/dotted/inline table, array of tables,
///   array of inline tables; see [`apply_inverse_field`]), and
///   the result is verified field by field before anything is
///   written: a shape that cannot be inverse-patched (a scalar
///   section where a prior value must be restored) is an error
///   with the file untouched, never a success that leaves the
///   patched values on disk.
/// - The current file is missing: recreate the snapshot, so a
///   delete during the window cannot strand the caller with no
///   config to reapply. Any other read failure, or a current
///   document that no longer parses as TOML (a hand edit broke
///   it), is an error and leaves the file untouched: guessing
///   would either clobber the edit or strand the patch, and
///   surfacing the rollback failure is the honest outcome.
///
/// Rollback-only, like [`restore_raw_bytes`]: the inverse patch
/// is *not* validated as a full `Config` or for proxy legality.
/// The restored values are the file's own previous values
/// (possibly an illegal enabled proxy this save was repairing),
/// and the preserved hand edit may itself be what made the
/// document invalid; validating here would refuse the rollback
/// and strand the half-applied patch. Callers must validate
/// before *adopting* the rolled-back file into runtime state —
/// the unified-proxy rollback does so through the reload path.
pub fn rollback_fields_preserving_concurrent_edits(
    path: &Path,
    snapshot: &[u8],
    fields: &[(&str, &str)],
) -> Result<(), String> {
    let current = match etlp_core::read_regular_file(path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return restore_raw_bytes(path, snapshot);
        }
        Err(e) => {
            return Err(format!(
                "read config for rollback {}: {e}",
                path.display()
            ));
        }
    };
    if current == snapshot {
        return Ok(());
    }
    let parse = |bytes: &[u8], what: &str| {
        let text = std::str::from_utf8(bytes)
            .map_err(|e| format!("{what} config is not valid UTF-8: {e}"))?;
        text.strip_prefix('\u{feff}')
            .unwrap_or(text)
            .parse::<toml_edit::DocumentMut>()
            .map_err(|e| format!("parse {what} config for rollback: {e}"))
    };
    let snapshot_doc = parse(snapshot, "snapshot")?;
    let mut current_doc = parse(&current, "current").map_err(|e| {
        format!(
            "{e}; leaving the current file untouched instead of \
             overwriting the concurrent edit with the snapshot"
        )
    })?;

    // Compare outside the patched fields: strip them from both
    // documents and compare the rendering. Decor/comments on
    // the patched keys themselves go with the keys, so a
    // comment-only change there still takes the verbatim path.
    // Stripping covers every section shape (see
    // `strip_section_field`), so a hand edit that merely
    // reshaped the section around the patched keys is still
    // recognised as an edit outside them via the shape that
    // remains.
    let mut snapshot_rest = snapshot_doc.clone();
    let mut current_rest = current_doc.clone();
    for (section, key) in fields {
        strip_section_field(&mut snapshot_rest, section, key);
        strip_section_field(&mut current_rest, section, key);
    }
    // A section the patch created (or emptied) renders as a
    // bare header once its patched keys are stripped; that
    // header alone is not a hand edit, so drop empty,
    // comment-free section tables from both sides before
    // comparing. Otherwise a snapshot without `[dev]` would
    // take the inverse path and leave an empty `[dev]` header
    // behind instead of restoring verbatim.
    for (section, _) in fields {
        for doc in [&mut snapshot_rest, &mut current_rest] {
            let bare_header = doc
                .get(section)
                .and_then(|item| item.as_table())
                .is_some_and(|tbl| {
                    tbl.is_empty()
                        && tbl.decor().prefix().is_none_or(|raw| {
                            raw.as_str().is_some_and(|s| s.trim().is_empty())
                        })
                        && tbl.decor().suffix().is_none_or(|raw| {
                            raw.as_str().is_some_and(|s| s.trim().is_empty())
                        })
                });
            if bare_header {
                doc.remove(section);
            }
        }
    }
    if snapshot_rest.to_string() == current_rest.to_string() {
        return restore_raw_bytes(path, snapshot);
    }

    // Inverse patch onto the current document. Prior items are
    // cloned from the snapshot document itself (not from a
    // config loaded earlier), so a hand edit of the patched
    // fields that landed between that load and the snapshot is
    // restored exactly, representation included.
    let priors: Vec<Option<toml_edit::Item>> = fields
        .iter()
        .map(|(section, key)| {
            section_field_items(&snapshot_doc, section, key)
                .first()
                .map(|item| (*item).clone())
        })
        .collect();
    for ((section, key), prior) in fields.iter().zip(&priors) {
        apply_inverse_field(&mut current_doc, section, key, prior.clone())?;
    }
    // Postcondition, checked before writing: every field must
    // now hold exactly its snapshot value (or be absent). This
    // is the invariant the caller relies on — `Ok` must never
    // leave a patched value on disk — so any section shape the
    // inverse patch failed to reach surfaces as an error with
    // the file untouched instead of a false success.
    for ((section, key), prior) in fields.iter().zip(&priors) {
        let occurrences = section_field_items(&current_doc, section, key);
        let settled = match prior {
            None => occurrences.is_empty(),
            Some(prior) => {
                occurrences.len() == 1
                    && rollback_item_matches(occurrences[0], prior)
            }
        };
        if !settled {
            return Err(format!(
                "rollback of [{section}] {key} did not settle; \
                 leaving the current file untouched instead of \
                 overwriting the concurrent edit"
            ));
        }
    }
    // The rendered text must re-parse: the field postcondition
    // above inspects the in-memory items, but decoration carried
    // over from the snapshot (e.g. a trailing comment on the
    // prior value) can render invalid TOML in the hand edit's
    // section shape (a comment inside an inline table swallows
    // its closing brace). Never write a document that does not
    // parse, and never report success for one.
    let rendered = current_doc.to_string();
    if let Err(e) = rendered.parse::<toml_edit::DocumentMut>() {
        return Err(format!(
            "rollback rendered invalid TOML ({e}); leaving the \
             current file untouched instead of overwriting the \
             concurrent edit"
        ));
    }
    write_config_str(path, &rendered)
}

/// Read the current config text for patching.
///
/// Local deviation (config-writer + non-regular-file closures): only
/// a genuinely absent file starts from an empty document.
/// `path.exists()` is also false on permission errors, which would
/// silently discard every existing key and overwrite the file with
/// just this patch; and patching runs under the config lock, so a
/// FIFO at the config path must error here, not block the open
/// forever. `NotFound` still means genuinely absent.
fn read_config_for_patch(path: &Path) -> Result<String, String> {
    match etlp_core::read_regular_file_to_string(path) {
        Ok(content) => Ok(content),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
        Err(e) => Err(format!("read config: {e}")),
    }
}

/// Patch one or more fields in a TOML config file in a single atomic write
/// without touching any other keys, comments, or whitespace.
pub fn patch_fields(
    path: &Path,
    patches: &[(&str, &str, &serde_json::Value)],
) -> Result<(), String> {
    let content = read_config_for_patch(path)?;
    if !content.is_empty() {
        // Refuse to edit a file the app itself cannot parse: a hand-edited
        // typo elsewhere must be surfaced, never silently rewritten.
        // Validating the same snapshot that is then patched (instead
        // of re-reading) keeps the check and the edit on one version.
        etlp_config::Config::parse_toml(&content, path)
            .map_err(|e| format!("parse config: {e}"))?;
    }
    patch_fields_unchecked(path, &content, patches)
}

/// Patch fields after the caller has already validated the config file
/// (e.g. with `etlp_config::Config::load_file` / `load_or_default_config`).
///
/// Skips the redundant full `Config` pre-parse that [`patch_fields`]
/// performs, so a save path that already loaded the config parses it
/// only once per side of the write. The patched document is still
/// validated as a full `Config` before persisting (local deviation,
/// see `patch_fields_unchecked`).
pub fn patch_fields_prevalidated(
    path: &Path,
    patches: &[(&str, &str, &serde_json::Value)],
) -> Result<(), String> {
    let content = read_config_for_patch(path)?;
    patch_fields_unchecked(path, &content, patches)
}

fn patch_fields_unchecked(
    path: &Path,
    content: &str,
    patches: &[(&str, &str, &serde_json::Value)],
) -> Result<(), String> {
    let mut doc = content
        .parse::<toml_edit::DocumentMut>()
        .map_err(|e| format!("parse toml: {e}"))?;

    for (section, key, value) in patches {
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
    }

    // Local deviation from upstream: validate the patched document as a
    // full Config before persisting, so a type/enum-invalid value is
    // rejected with the live file (and running state) untouched instead
    // of being written first and only failing the subsequent reload.
    let patched = doc.to_string();
    let parsed = etlp_config::Config::parse_toml(&patched, path)
        .map_err(|e| format!("patched config is invalid, not saved: {e}"))?;
    // The resulting document — not just the patched field — must
    // not carry an illegal enabled proxy: patching one proxy side
    // while the other is illegal, enabling over a stored illegal
    // address, or any unrelated patch over a hand-edited illegal
    // enabled proxy would otherwise land on disk and only fail the
    // subsequent reload/adoption (or, on the in-memory adoption
    // path, be adopted and silently connect directly). Fixing the
    // proxy (both sides), switching it off, or clearing it still
    // lands, because the result then validates; a disabled proxy's
    // retained addresses stay inert.
    validate_enabled_proxy_config(&parsed)
        .map_err(|e| format!("patched config is invalid, not saved: {e}"))?;

    // Write with platform-appropriate encoding (UTF-8 BOM on Windows) so the
    // file renders correctly in native editors; creates parent dirs as needed.
    write_config_str(path, &patched)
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
    patch_fields(path, &[(section, key, value)])
}

/// Set `key` to `item` while preserving any existing formatting.
///
/// `toml_edit::Table::insert` replaces the whole entry, discarding the key's
/// leading comment and the value's inline trailing comment. To keep a
/// hand-edited file intact we instead overwrite only the leaf value when the
/// key already exists, copying the previous value's decoration (whitespace and
/// inline comments) onto the new one. The key node itself is untouched, so its
/// own leading comment survives. Brand-new keys are appended normally.
/// Strip all decoration (spacing/comments) from a value and,
/// recursively, from any values nested in arrays or inline
/// tables, so it renders validly in any section shape.
fn clear_value_decor(value: &mut toml_edit::Value) {
    value.decor_mut().clear();
    match value {
        toml_edit::Value::Array(arr) => {
            arr.set_trailing_comma(false);
            arr.set_trailing("");
            for item in arr.iter_mut() {
                clear_value_decor(item);
            }
        }
        toml_edit::Value::InlineTable(tbl) => {
            tbl.set_trailing_comma(false);
            tbl.set_trailing("");
            for (_, value) in tbl.iter_mut() {
                clear_value_decor(value);
            }
        }
        _ => {}
    }
}

fn set_value_preserving_decor(
    tbl: &mut dyn toml_edit::TableLike,
    key: &str,
    item: toml_edit::Item,
) -> Result<(), String> {
    let Some(existing) = tbl.get_mut(key) else {
        // A brand-new key has no decoration of its own to
        // preserve, and the incoming item's decoration was
        // written for wherever it came from: a rollback prior
        // cloned from a plain table can carry a trailing
        // comment, which renders invalid TOML when inserted
        // into an inline table (the comment swallows the
        // closing brace). Drop it; the value is what matters.
        let mut item = item;
        if let Some(value) = item.as_value_mut() {
            clear_value_decor(value);
        }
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

    #[test]
    fn restore_raw_bytes_replaces_atomically_and_preserves_bytes() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("config.toml");
        std::fs::write(&path, b"new content").expect("seed");

        let raw: &[u8] = b"# comment\r\nkey = \"val\"\r\n\xff";
        restore_raw_bytes(&path, raw).expect("restore");

        assert_eq!(std::fs::read(&path).expect("read"), raw);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode =
                std::fs::metadata(&path).expect("meta").permissions().mode()
                    & 0o777;
            assert_eq!(mode, 0o600, "restored config must remain owner-only");
        }
        let leftovers: Vec<_> = std::fs::read_dir(dir.path())
            .expect("read_dir")
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(leftovers.is_empty(), "temp file must be cleaned up");
    }

    #[test]
    fn rollback_preserves_concurrent_hand_edit_outside_patched_fields() {
        // P2-1 discriminating rows: the whole-snapshot rollback
        // silently discarded a hand edit that landed during the
        // save window; the inverse patch must keep it while
        // restoring only the patched fields. Rows where nothing
        // outside the fields changed must stay byte-verbatim.
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("config.toml");
        let fields = [("dev", "proxy_http"), ("dev", "proxy_https")];
        let snapshot = "# mine\n\
            [emby]\nplayer = \"mpv\"\n\
            [dev]\n\
            proxy_http = \"\" # explicit empty\n\
            proxy_https = 'http://legacy.local:8443'\n";
        let patched = "# mine\n\
            [emby]\nplayer = \"mpv\"\n\
            [dev]\n\
            proxy_http = \"http://127.0.0.1:7890\" # explicit empty\n\
            proxy_https = \"http://127.0.0.1:7890\"\n";

        // No hand edit: verbatim snapshot, explicit empty and
        // literal-string representation included.
        std::fs::write(&path, patched).expect("write patched");
        rollback_fields_preserving_concurrent_edits(
            &path,
            snapshot.as_bytes(),
            &fields,
        )
        .expect("verbatim rollback");
        assert_eq!(std::fs::read_to_string(&path).expect("read"), snapshot);

        // Hand edit outside the fields (player + a new key +
        // comment): preserved; both proxy fields back to their
        // snapshot values, empty string included.
        let hand_edited = "# mine\n\
            [emby]\nplayer = \"vlc\" # switched while saving\n\
            [dev]\n\
            proxy_http = \"http://127.0.0.1:7890\" # explicit empty\n\
            proxy_https = \"http://127.0.0.1:7890\"\n\
            log_level = \"debug\"\n";
        std::fs::write(&path, hand_edited).expect("write hand edit");
        rollback_fields_preserving_concurrent_edits(
            &path,
            snapshot.as_bytes(),
            &fields,
        )
        .expect("inverse rollback");
        let after = std::fs::read_to_string(&path).expect("read");
        assert!(
            after.contains("player = \"vlc\" # switched while saving"),
            "hand edit lost: {after}"
        );
        assert!(after.contains("log_level = \"debug\""), "{after}");
        assert!(after.contains("proxy_http = \"\""), "{after}");
        assert!(
            after.contains("proxy_https = 'http://legacy.local:8443'"),
            "snapshot representation restored: {after}"
        );
        assert!(!after.contains("7890"), "patch not rolled back: {after}");

        // Prior keys absent: inverse patch removes the patched
        // keys and keeps the hand edit.
        let bare_snapshot = "[emby]\nplayer = \"mpv\"\n";
        let bare_patched = "[emby]\nplayer = \"vlc\"\n\
            [dev]\n\
            proxy_http = \"http://127.0.0.1:7890\"\n\
            proxy_https = \"http://127.0.0.1:7890\"\n";
        std::fs::write(&path, bare_patched).expect("write bare patched");
        rollback_fields_preserving_concurrent_edits(
            &path,
            bare_snapshot.as_bytes(),
            &fields,
        )
        .expect("removal rollback");
        let after = std::fs::read_to_string(&path).expect("read");
        assert!(after.contains("player = \"vlc\""), "{after}");
        assert!(!after.contains("proxy_http"), "{after}");
        assert!(!after.contains("proxy_https"), "{after}");

        // No hand edit and no [dev] in the snapshot: the
        // header the patch created is not a hand edit, so the
        // rollback is verbatim (no empty [dev] left behind).
        let no_dev_patched = "[emby]\nplayer = \"mpv\"\n\
            [dev]\n\
            proxy_http = \"http://127.0.0.1:7890\"\n\
            proxy_https = \"http://127.0.0.1:7890\"\n";
        std::fs::write(&path, no_dev_patched).expect("write no-dev patched");
        rollback_fields_preserving_concurrent_edits(
            &path,
            bare_snapshot.as_bytes(),
            &fields,
        )
        .expect("no-dev verbatim rollback");
        assert_eq!(
            std::fs::read_to_string(&path).expect("read"),
            bare_snapshot
        );

        // Hand edit of the patched fields alone is superseded
        // by the rollback (verbatim snapshot), as before.
        let proxy_only = patched.replace("7890", "9999");
        std::fs::write(&path, &proxy_only).expect("write proxy edit");
        rollback_fields_preserving_concurrent_edits(
            &path,
            snapshot.as_bytes(),
            &fields,
        )
        .expect("proxy-only rollback");
        assert_eq!(std::fs::read_to_string(&path).expect("read"), snapshot);

        // A hand edit that broke TOML syntax is preserved and
        // the rollback reports failure instead of clobbering it
        // with the snapshot.
        let broken = format!("{patched}[dev\n");
        std::fs::write(&path, &broken).expect("write broken");
        let err = rollback_fields_preserving_concurrent_edits(
            &path,
            snapshot.as_bytes(),
            &fields,
        )
        .expect_err("broken current must not be clobbered");
        assert!(err.contains("untouched"), "unexpected: {err}");
        assert_eq!(std::fs::read_to_string(&path).expect("read"), broken);

        // Deleted during the window: snapshot recreated.
        std::fs::remove_file(&path).expect("delete");
        rollback_fields_preserving_concurrent_edits(
            &path,
            snapshot.as_bytes(),
            &fields,
        )
        .expect("recreate rollback");
        assert_eq!(std::fs::read_to_string(&path).expect("read"), snapshot);

        // Restoring a prior illegal enabled proxy (the repair
        // save being rolled back) must land even with a hand
        // edit present: rollback does not re-validate, or it
        // would strand the half-applied patch.
        let illegal_snapshot = "[dev]\n\
            proxy_http = \"socks5://127.0.0.1:1080\"\n\
            proxy_https = \"socks5://127.0.0.1:1080\"\n\
            proxy_enabled = true\n";
        let illegal_hand = "[emby]\nplayer = \"vlc\"\n\
            [dev]\n\
            proxy_http = \"http://127.0.0.1:7890\"\n\
            proxy_https = \"http://127.0.0.1:7890\"\n\
            proxy_enabled = true\n";
        std::fs::write(&path, illegal_hand).expect("write illegal hand");
        rollback_fields_preserving_concurrent_edits(
            &path,
            illegal_snapshot.as_bytes(),
            &fields,
        )
        .expect("illegal prior rollback");
        let after = std::fs::read_to_string(&path).expect("read");
        assert!(after.contains("player = \"vlc\""), "{after}");
        assert_eq!(after.matches("socks5://").count(), 2, "{after}");
    }

    #[test]
    fn rollback_inverse_patch_covers_non_table_section_shapes() {
        // P2-1 (v15 regression): a hand edit that reshaped
        // `[dev]` during the save window — array of tables,
        // inline table, scalar, array of inline tables, dotted
        // keys — must not make the inverse patch a silent
        // no-op that reports success with the patched proxy
        // values still on disk, nor strand it with an error
        // when the shape can be inverse-patched in place.
        // Every current document also carries a hand edit
        // outside the proxy fields (`player = "vlc"`, plus a
        // `log_level` inside the reshaped section where the
        // shape allows one) to force the inverse path; both
        // must survive, and `7890` must never survive an `Ok`.
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("config.toml");
        let fields = [("dev", "proxy_http"), ("dev", "proxy_https")];
        let no_prior = "[emby]\nplayer = \"mpv\"\n";
        let with_prior = "[emby]\nplayer = \"mpv\"\n\
            [dev]\n\
            proxy_http = \"http://old-http.local:8080\"\n\
            proxy_https = \"http://old-https.local:8443\"\n";
        // (name, snapshot, current, must contain, must not contain)
        type OkCase<'a> =
            (&'a str, &'a str, &'a str, &'a [&'a str], &'a [&'a str]);
        let ok_cases: &[OkCase<'_>] = &[
            (
                "array-of-tables, no prior",
                no_prior,
                "[emby]\nplayer = \"vlc\"\n\
                 [[dev]]\n\
                 proxy_http = \"http://127.0.0.1:7890\"\n\
                 proxy_https = \"http://127.0.0.1:7890\"\n\
                 log_level = \"debug\"\n",
                &["player = \"vlc\"", "[[dev]]", "log_level = \"debug\""],
                &["7890", "proxy_http", "proxy_https"],
            ),
            (
                "array-of-tables, prior restored into the element",
                with_prior,
                "[emby]\nplayer = \"vlc\"\n\
                 [[dev]]\n\
                 proxy_http = \"http://127.0.0.1:7890\"\n\
                 proxy_https = \"http://127.0.0.1:7890\"\n\
                 log_level = \"debug\"\n",
                &[
                    "player = \"vlc\"",
                    "old-http.local",
                    "old-https.local",
                    "log_level = \"debug\"",
                ],
                &["7890"],
            ),
            (
                "array-of-tables, prior in first element only",
                with_prior,
                "[emby]\nplayer = \"vlc\"\n\
                 [[dev]]\nproxy_http = \"http://127.0.0.1:7890\"\n\
                 [[dev]]\n\
                 proxy_http = \"http://127.0.0.1:7890\"\n\
                 proxy_https = \"http://127.0.0.1:7890\"\n\
                 other = 1\n",
                &["player = \"vlc\"", "old-http.local", "other = 1"],
                &["7890"],
            ),
            (
                "inline table, no prior",
                no_prior,
                "dev = { proxy_http = \"http://127.0.0.1:7890\", \
                 proxy_https = \"http://127.0.0.1:7890\", \
                 log_level = \"debug\" }\n\
                 [emby]\nplayer = \"vlc\"\n",
                &["player = \"vlc\"", "log_level = \"debug\""],
                &["7890", "proxy_http", "proxy_https"],
            ),
            (
                "inline table, prior restored in place",
                with_prior,
                "dev = { proxy_http = \"http://127.0.0.1:7890\", \
                 proxy_https = \"http://127.0.0.1:7890\", \
                 log_level = \"debug\" }\n\
                 [emby]\nplayer = \"vlc\"\n",
                &[
                    "player = \"vlc\"",
                    "old-http.local",
                    "old-https.local",
                    "log_level = \"debug\"",
                ],
                &["7890"],
            ),
            (
                "scalar section, no prior: patched values already gone",
                no_prior,
                "dev = \"hand-written\"\n[emby]\nplayer = \"vlc\"\n",
                &["player = \"vlc\"", "dev = \"hand-written\""],
                &["7890", "proxy_http"],
            ),
            (
                "array of inline tables, no prior",
                no_prior,
                "dev = [{ proxy_http = \"http://127.0.0.1:7890\", \
                 log_level = \"debug\" }, \
                 { proxy_https = \"http://127.0.0.1:7890\" }]\n\
                 [emby]\nplayer = \"vlc\"\n",
                &["player = \"vlc\"", "log_level = \"debug\""],
                &["7890", "proxy_http", "proxy_https"],
            ),
            (
                "array of inline tables, prior in first element only",
                with_prior,
                "dev = [{ proxy_http = \"http://127.0.0.1:7890\", \
                 log_level = \"debug\" }, \
                 { proxy_http = \"http://127.0.0.1:7890\", \
                 proxy_https = \"http://127.0.0.1:7890\" }]\n\
                 [emby]\nplayer = \"vlc\"\n",
                &[
                    "player = \"vlc\"",
                    "old-http.local",
                    "old-https.local",
                    "log_level = \"debug\"",
                ],
                &["7890"],
            ),
            (
                "dotted keys, no prior",
                no_prior,
                "dev.proxy_http = \"http://127.0.0.1:7890\"\n\
                 dev.proxy_https = \"http://127.0.0.1:7890\"\n\
                 dev.log_level = \"debug\"\n\
                 [emby]\nplayer = \"vlc\"\n",
                &["player = \"vlc\"", "dev.log_level = \"debug\""],
                &["7890", "proxy_http", "proxy_https"],
            ),
            (
                "dotted keys, prior restored",
                with_prior,
                "dev.proxy_http = \"http://127.0.0.1:7890\"\n\
                 dev.log_level = \"debug\"\n\
                 [emby]\nplayer = \"vlc\"\n",
                &[
                    "player = \"vlc\"",
                    "old-http.local",
                    "old-https.local",
                    "dev.log_level = \"debug\"",
                ],
                &["7890"],
            ),
            (
                "snapshot itself array-of-tables",
                "[[dev]]\n\
                 proxy_http = \"http://old-http.local:8080\"\n\
                 proxy_https = \"http://old-https.local:8443\"\n\
                 [emby]\nplayer = \"mpv\"\n",
                "[emby]\nplayer = \"vlc\"\n\
                 [dev]\n\
                 proxy_http = \"http://127.0.0.1:7890\"\n\
                 proxy_https = \"http://127.0.0.1:7890\"\n",
                &["player = \"vlc\"", "old-http.local", "old-https.local"],
                &["7890"],
            ),
            (
                "snapshot itself inline table",
                "dev = { proxy_http = \"http://old-http.local:8080\", \
                 proxy_https = \"http://old-https.local:8443\" }\n\
                 [emby]\nplayer = \"mpv\"\n",
                "[emby]\nplayer = \"vlc\"\n\
                 [dev]\n\
                 proxy_http = \"http://127.0.0.1:7890\"\n\
                 proxy_https = \"http://127.0.0.1:7890\"\n",
                &["player = \"vlc\"", "old-http.local", "old-https.local"],
                &["7890"],
            ),
            (
                // Decor regression: the priors carry trailing
                // comments from the plain-table snapshot; the
                // hand edit reshaped [dev] into an inline table
                // without the proxy keys, so the inverse patch
                // inserts them. Carrying the comment decor over
                // would swallow the closing brace and write
                // unparseable TOML while reporting Ok.
                "inline table, commented prior inserted",
                "[emby]\nplayer = \"mpv\"\n\
                 [dev]\n\
                 proxy_http = \"http://old-http.local:8080\" # my proxy\n\
                 proxy_https = \"http://old-https.local:8443\" # secure\n",
                "dev = { log_level = \"debug\" }\n\
                 [emby]\nplayer = \"vlc\"\n",
                &[
                    "player = \"vlc\"",
                    "log_level = \"debug\"",
                    "old-http.local",
                    "old-https.local",
                ],
                &["7890", "# my proxy", "# secure"],
            ),
            (
                "array of inline tables, commented prior inserted",
                "[emby]\nplayer = \"mpv\"\n\
                 [dev]\n\
                 proxy_http = \"http://old-http.local:8080\" # my proxy\n\
                 proxy_https = \"http://old-https.local:8443\" # secure\n",
                "dev = [{ log_level = \"debug\" }]\n\
                 [emby]\nplayer = \"vlc\"\n",
                &[
                    "player = \"vlc\"",
                    "log_level = \"debug\"",
                    "old-http.local",
                    "old-https.local",
                ],
                &["7890", "# my proxy", "# secure"],
            ),
            (
                "reshaped section alone, no prior: shape kept, patch gone",
                no_prior,
                "[[dev]]\n\
                 proxy_http = \"http://127.0.0.1:7890\"\n\
                 proxy_https = \"http://127.0.0.1:7890\"\n\
                 [emby]\nplayer = \"mpv\"\n",
                &["player = \"mpv\""],
                &["7890", "proxy_http", "proxy_https"],
            ),
        ];
        for (name, snapshot, current, contains, absent) in ok_cases {
            std::fs::write(&path, current).expect("write current");
            rollback_fields_preserving_concurrent_edits(
                &path,
                snapshot.as_bytes(),
                &fields,
            )
            .unwrap_or_else(|e| panic!("{name}: rollback failed: {e}"));
            let after = std::fs::read_to_string(&path).expect("read");
            // An Ok rollback must never leave unparseable TOML
            // behind (decor carried into a reshaped section).
            after.parse::<toml_edit::DocumentMut>().unwrap_or_else(|e| {
                panic!("{name}: rollback wrote invalid TOML: {e}\n{after}")
            });
            for needle in *contains {
                assert!(
                    after.contains(needle),
                    "{name}: missing {needle:?} in {after}"
                );
            }
            for needle in *absent {
                assert!(
                    !after.contains(needle),
                    "{name}: {needle:?} survived rollback in {after}"
                );
            }
            // Exactly one restored occurrence of each prior
            // value, even when several elements held the patch.
            if snapshot.contains("old-http.local") {
                assert_eq!(
                    after.matches("old-http.local").count(),
                    1,
                    "{name}: prior must survive exactly once in {after}"
                );
                assert_eq!(
                    after.matches("old-https.local").count(),
                    1,
                    "{name}: prior must survive exactly once in {after}"
                );
            }
        }

        // Shapes with nowhere to restore a prior value into
        // error with the file byte-identical: never a false
        // success, never a clobbered hand edit.
        for (name, current) in [
            (
                "scalar section, prior present",
                "dev = \"hand-written\"\n[emby]\nplayer = \"vlc\"\n",
            ),
            (
                "scalar array section, prior present",
                "dev = [1, 2]\n[emby]\nplayer = \"vlc\"\n",
            ),
        ] {
            std::fs::write(&path, current).expect("write current");
            let err = rollback_fields_preserving_concurrent_edits(
                &path,
                with_prior.as_bytes(),
                &fields,
            )
            .expect_err(name);
            assert!(err.contains("untouched"), "{name}: {err}");
            assert_eq!(
                std::fs::read_to_string(&path).expect("read"),
                current,
                "{name}: failed rollback must leave the file untouched"
            );
        }
    }

    #[test]
    fn patch_rejects_resulting_illegal_enabled_proxy_without_writing() {
        // Every patch entry point validates the resulting
        // document: the patched field being legal is not enough
        // when the other proxy side (or a hand edit preserved by
        // the patch snapshot) is illegal while enabled.
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("config.toml");
        let illegal_https = "[dev]\n\
            proxy_http = \"http://127.0.0.1:7890\"\n\
            proxy_https = \"socks5://127.0.0.1:1080\"\n\
            proxy_enabled = true\n";
        let illegal_http = "[dev]\n\
            proxy_http = \"socks5://127.0.0.1:1080\"\n\
            proxy_https = \"http://127.0.0.1:7890\"\n\
            proxy_enabled = true\n";
        let legal =
            serde_json::Value::String("http://127.0.0.1:7891".to_owned());
        for (original, section, key, value, needle) in [
            // Patching the legal side: the other side stays
            // illegal, so nothing may land.
            (
                illegal_https,
                "dev",
                "proxy_http",
                legal.clone(),
                "dev.proxy_https",
            ),
            (
                illegal_http,
                "dev",
                "proxy_https",
                legal.clone(),
                "dev.proxy_http",
            ),
            // Unrelated patch over a hand-edited illegal enabled
            // proxy (the snapshot the patch preserves).
            (
                illegal_https,
                "emby",
                "fullscreen",
                serde_json::Value::Bool(true),
                "dev.proxy_https",
            ),
            // Clearing one side does not fix the other.
            (
                illegal_https,
                "dev",
                "proxy_http",
                serde_json::Value::Null,
                "dev.proxy_https",
            ),
        ] {
            std::fs::write(&path, original).expect("write original");
            // Cover both patch entry points across the cases.
            let err = if key == "fullscreen" {
                patch_fields_prevalidated(&path, &[(section, key, &value)])
                    .expect_err("illegal enabled proxy must be rejected")
            } else {
                patch_field(&path, section, key, &value)
                    .expect_err("illegal enabled proxy must be rejected")
            };
            assert!(err.contains(needle), "unexpected error: {err}");
            assert!(err.contains("not saved"), "unexpected error: {err}");
            assert_eq!(
                std::fs::read_to_string(&path).expect("read"),
                original,
                "rejected patch must leave the file byte-identical"
            );
        }

        // Enabling over a stored illegal address is rejected;
        // the disabled file itself is untouched.
        let disabled_illegal = "[dev]\n\
            proxy_http = \"socks5://127.0.0.1:1080\"\n\
            proxy_enabled = false\n";
        std::fs::write(&path, disabled_illegal).expect("write disabled");
        let err = patch_field(
            &path,
            "dev",
            "proxy_enabled",
            &serde_json::Value::Bool(true),
        )
        .expect_err("enabling illegal proxy must be rejected");
        assert!(err.contains("dev.proxy_http"), "unexpected: {err}");
        assert_eq!(
            std::fs::read_to_string(&path).expect("read"),
            disabled_illegal
        );

        // Repair paths still land: switching off, fixing both
        // sides in one patch, and any patch while disabled
        // (retained addresses are inert).
        std::fs::write(&path, illegal_https).expect("write illegal");
        patch_field(
            &path,
            "dev",
            "proxy_enabled",
            &serde_json::Value::Bool(false),
        )
        .expect("switching off must land");
        patch_field(
            &path,
            "emby",
            "fullscreen",
            &serde_json::Value::Bool(true),
        )
        .expect("unrelated patch while disabled must land");

        std::fs::write(&path, illegal_https).expect("write illegal");
        patch_fields(
            &path,
            &[
                ("dev", "proxy_http", &legal),
                ("dev", "proxy_https", &legal),
            ],
        )
        .expect("fixing both sides must land");
        let fixed = std::fs::read_to_string(&path).expect("read fixed");
        assert!(!fixed.contains("socks5"), "both sides fixed: {fixed}");
    }
}

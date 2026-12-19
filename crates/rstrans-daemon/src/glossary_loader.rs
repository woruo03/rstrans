//! Workspace glossary loader merging `.rstrans-glossary.json` into `GlossaryConfig`.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::Path;

use rstrans_protocol::config::GlossaryConfig;
use serde::Deserialize;

/// Optional project-level glossary file name checked under each workspace root.
pub(crate) const GLOSSARY_FILE_NAME: &str = ".rstrans-glossary.json";

/// Maximum accepted size for a workspace `.rstrans-glossary.json` file (1 MiB).
const MAX_GLOSSARY_FILE_BYTES: u64 = 1_048_576;

#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct WorkspaceGlossaryFile {
    do_not_translate: Vec<String>,
    terms: BTreeMap<String, String>,
}

/// Load optional `<workspace_root>/.rstrans-glossary.json` files and merge them
/// with the user's configured [`GlossaryConfig`].
///
/// Missing files are ignored silently. Symlinks, special files, files exceeding
/// 1 MiB, and unreadable or malformed files emit a warning log and are skipped
/// without failing configuration updates.
///
/// Precedence: explicit user `settings.json` `glossary.terms` entries take
/// precedence over workspace glossary entries.
pub(crate) fn merge_workspace_glossaries(
    base: &GlossaryConfig,
    workspace_roots: &[String],
) -> GlossaryConfig {
    let mut merged = base.clone();
    let mut seen_dnt: BTreeSet<String> = merged.do_not_translate.iter().cloned().collect();

    for root in workspace_roots {
        let path = Path::new(root).join(GLOSSARY_FILE_NAME);
        let Some(contents) = read_regular_glossary_file(&path) else {
            continue;
        };

        let file_glossary: WorkspaceGlossaryFile = match serde_json::from_str(&contents) {
            Ok(parsed) => parsed,
            Err(err) => {
                tracing::warn!(
                    path = %path.display(),
                    error = %err,
                    "ignoring malformed workspace glossary"
                );
                continue;
            }
        };

        for term in file_glossary.do_not_translate {
            let trimmed = term.trim();
            if !trimmed.is_empty() && seen_dnt.insert(trimmed.to_owned()) {
                merged.do_not_translate.push(trimmed.to_owned());
            }
        }

        for (src, dst) in file_glossary.terms {
            let src_trimmed = src.trim();
            if !src_trimmed.is_empty() {
                merged.terms.entry(src_trimmed.to_owned()).or_insert(dst);
            }
        }
    }

    merged
}

fn read_regular_glossary_file(path: &Path) -> Option<String> {
    let meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return None,
        Err(err) => {
            tracing::warn!(
                path = %path.display(),
                error = %err,
                "failed to stat workspace glossary"
            );
            return None;
        }
    };

    if !meta.file_type().is_file() {
        tracing::warn!(
            path = %path.display(),
            "ignoring non-regular workspace glossary (symlink or special file)"
        );
        return None;
    }

    if meta.len() > MAX_GLOSSARY_FILE_BYTES {
        tracing::warn!(
            path = %path.display(),
            size_bytes = meta.len(),
            max_bytes = MAX_GLOSSARY_FILE_BYTES,
            "ignoring oversized workspace glossary"
        );
        return None;
    }

    let file = match File::open(path) {
        Ok(file) => file,
        Err(err) => {
            tracing::warn!(
                path = %path.display(),
                error = %err,
                "failed to open workspace glossary"
            );
            return None;
        }
    };

    let mut contents = String::new();
    let limit = MAX_GLOSSARY_FILE_BYTES.saturating_add(1);
    if let Err(err) = file.take(limit).read_to_string(&mut contents) {
        tracing::warn!(
            path = %path.display(),
            error = %err,
            "failed to read workspace glossary"
        );
        return None;
    }

    let actual_bytes = u64::try_from(contents.len()).unwrap_or(u64::MAX);
    if actual_bytes > MAX_GLOSSARY_FILE_BYTES {
        tracing::warn!(
            path = %path.display(),
            max_bytes = MAX_GLOSSARY_FILE_BYTES,
            "ignoring workspace glossary that grew beyond size limit while reading"
        );
        return None;
    }

    Some(contents)
}

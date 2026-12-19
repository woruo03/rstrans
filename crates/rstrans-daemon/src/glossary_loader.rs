//! Workspace glossary loader merging `.rstrans-glossary.json` into `GlossaryConfig`.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use rstrans_protocol::config::GlossaryConfig;
use serde::Deserialize;

/// Optional project-level glossary file name checked under each workspace root.
pub(crate) const GLOSSARY_FILE_NAME: &str = ".rstrans-glossary.json";

#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct WorkspaceGlossaryFile {
    do_not_translate: Vec<String>,
    terms: BTreeMap<String, String>,
}

/// Load optional `<workspace_root>/.rstrans-glossary.json` files and merge them
/// with the user's configured [`GlossaryConfig`].
///
/// Missing files are ignored silently. Unreadable or malformed files emit a
/// warning log and are skipped without failing configuration updates.
pub(crate) fn merge_workspace_glossaries(
    base: &GlossaryConfig,
    workspace_roots: &[String],
) -> GlossaryConfig {
    let mut merged = base.clone();
    let mut seen_dnt: BTreeSet<String> = merged.do_not_translate.iter().cloned().collect();

    for root in workspace_roots {
        let path = Path::new(root).join(GLOSSARY_FILE_NAME);
        let contents = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
            Err(err) => {
                tracing::warn!(path = %path.display(), error = %err, "failed to read workspace glossary");
                continue;
            }
        };

        let file_glossary: WorkspaceGlossaryFile = match serde_json::from_str(&contents) {
            Ok(parsed) => parsed,
            Err(err) => {
                tracing::warn!(path = %path.display(), error = %err, "ignoring malformed workspace glossary");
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
                merged.terms.insert(src_trimmed.to_owned(), dst);
            }
        }
    }

    merged
}

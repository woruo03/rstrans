//! Workspace glossary loader merging `.vscode/.rstrans-glossary.json` (and root fallback) into `GlossaryConfig`.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::Path;

use rstrans_protocol::config::GlossaryConfig;
use serde::Deserialize;

/// Optional project-level glossary file name.
pub(crate) const GLOSSARY_FILE_NAME: &str = ".rstrans-glossary.json";

/// Default subdirectory under each workspace root checked first for the glossary file.
const VSCODE_DIR_NAME: &str = ".vscode";

/// Maximum accepted size for a workspace `.rstrans-glossary.json` file (1 MiB).
const MAX_GLOSSARY_FILE_BYTES: u64 = 1_048_576;

#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct WorkspaceGlossaryFile {
    do_not_translate: Vec<String>,
    terms: BTreeMap<String, String>,
}

/// Load optional `<workspace_root>/.vscode/.rstrans-glossary.json` (default) and
/// `<workspace_root>/.rstrans-glossary.json` (fallback) files and merge them
/// with the user's configured [`GlossaryConfig`].
///
/// Missing files are ignored silently. Symlinks, special files, files exceeding
/// 1 MiB, and unreadable or malformed files emit a warning log and are skipped
/// without failing configuration updates.
///
/// Precedence: explicit user `settings.json` `glossary.terms` entries take
/// precedence over `.vscode/.rstrans-glossary.json`, which takes precedence over
/// root `.rstrans-glossary.json`.
pub(crate) fn merge_workspace_glossaries(
    base: &GlossaryConfig,
    workspace_roots: &[String],
) -> GlossaryConfig {
    let mut merged = base.clone();
    let mut seen_dnt: BTreeSet<String> = merged
        .do_not_translate
        .iter()
        .map(|s| s.trim().to_owned())
        .collect();

    for root in workspace_roots {
        if root.trim().is_empty() {
            continue;
        }
        let root_path = Path::new(root);
        if !root_path.is_absolute() {
            tracing::warn!(
                path = %root_path.display(),
                "ignoring relative workspace root for glossary loading"
            );
            continue;
        }
        let Ok(canon_root) = fs::canonicalize(root_path) else {
            continue;
        };

        let mut candidates = Vec::with_capacity(2);
        let vscode_dir = root_path.join(VSCODE_DIR_NAME);
        match fs::symlink_metadata(&vscode_dir) {
            Ok(meta) if meta.file_type().is_dir() => {
                candidates.push(vscode_dir.join(GLOSSARY_FILE_NAME));
            }
            Ok(_) => {
                tracing::warn!(
                    path = %vscode_dir.display(),
                    "ignoring non-directory or symlinked .vscode directory for glossary loading"
                );
            }
            Err(_) => {}
        }
        candidates.push(root_path.join(GLOSSARY_FILE_NAME));

        for path in candidates {
            let Some(contents) = read_regular_glossary_file(&path, &canon_root) else {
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
                let dst_trimmed = dst.trim();
                if !src_trimmed.is_empty() && !dst_trimmed.is_empty() {
                    merged
                        .terms
                        .entry(src_trimmed.to_owned())
                        .or_insert_with(|| dst_trimmed.to_owned());
                }
            }
        }
    }

    merged
}

fn read_regular_glossary_file(path: &Path, canon_root: &Path) -> Option<String> {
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

    let canon_path = match fs::canonicalize(path) {
        Ok(canon) => canon,
        Err(err) => {
            tracing::warn!(
                path = %path.display(),
                error = %err,
                "failed to canonicalize workspace glossary"
            );
            return None;
        }
    };
    if !canon_path.starts_with(canon_root) {
        tracing::warn!(
            path = %path.display(),
            "ignoring workspace glossary escaping workspace root"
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

    let opened_meta = match file.metadata() {
        Ok(m) => m,
        Err(err) => {
            tracing::warn!(
                path = %path.display(),
                error = %err,
                "failed to inspect opened workspace glossary"
            );
            return None;
        }
    };
    if !opened_meta.file_type().is_file() || opened_meta.len() > MAX_GLOSSARY_FILE_BYTES {
        tracing::warn!(
            path = %path.display(),
            "ignoring workspace glossary that changed type or size during open"
        );
        return None;
    }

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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefers_vscode_glossary_over_root_and_respects_user_base() {
        let dir_name = format!("rstrans-glossary-test-{}", std::process::id());
        let temp_dir = std::env::temp_dir().join(dir_name);
        let _ = fs::remove_dir_all(&temp_dir);
        let vscode_dir = temp_dir.join(VSCODE_DIR_NAME);
        fs::create_dir_all(&vscode_dir).expect("create .vscode dir");

        fs::write(
            vscode_dir.join(GLOSSARY_FILE_NAME),
            r#"{"doNotTranslate":["RsTrans"],"terms":{"daemon":"守护进程","shared":"vscode版"}}"#,
        )
        .expect("write .vscode glossary");

        fs::write(
            temp_dir.join(GLOSSARY_FILE_NAME),
            r#"{"doNotTranslate":["RootTerm"],"terms":{"shared":"root版","rootOnly":"根目录"}}"#,
        )
        .expect("write root glossary");

        let mut base = GlossaryConfig::default();
        base.terms
            .insert("daemon".to_owned(), "用户覆盖".to_owned());

        let roots = vec![temp_dir.to_string_lossy().into_owned()];
        let merged = merge_workspace_glossaries(&base, &roots);

        assert_eq!(
            merged.terms.get("daemon").map(String::as_str),
            Some("用户覆盖")
        );
        assert_eq!(
            merged.terms.get("shared").map(String::as_str),
            Some("vscode版")
        );
        assert_eq!(
            merged.terms.get("rootOnly").map(String::as_str),
            Some("根目录")
        );
        assert!(merged.do_not_translate.iter().any(|t| t == "RsTrans"));
        assert!(merged.do_not_translate.iter().any(|t| t == "RootTerm"));

        let _ = fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn malformed_vscode_glossary_still_loads_valid_root_fallback() {
        let dir_name = format!("rstrans-glossary-malformed-{}", std::process::id());
        let temp_dir = std::env::temp_dir().join(dir_name);
        let _ = fs::remove_dir_all(&temp_dir);
        let vscode_dir = temp_dir.join(VSCODE_DIR_NAME);
        fs::create_dir_all(&vscode_dir).expect("create .vscode dir");

        fs::write(vscode_dir.join(GLOSSARY_FILE_NAME), "{ bad json")
            .expect("write malformed .vscode glossary");
        fs::write(
            temp_dir.join(GLOSSARY_FILE_NAME),
            r#"{"doNotTranslate":["FallbackTerm"],"terms":{"rpc":"远程调用"}}"#,
        )
        .expect("write valid root glossary");

        let roots = vec![temp_dir.to_string_lossy().into_owned()];
        let merged = merge_workspace_glossaries(&GlossaryConfig::default(), &roots);

        assert_eq!(
            merged.terms.get("rpc").map(String::as_str),
            Some("远程调用")
        );
        assert!(merged.do_not_translate.iter().any(|t| t == "FallbackTerm"));

        let _ = fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn skips_blank_translation_targets_and_deduplicates_trimmed_dnt() {
        let dir_name = format!("rstrans_glossary_blank_dedup_{}", std::process::id());
        let temp_dir = std::env::temp_dir().join(dir_name);
        let _ = fs::remove_dir_all(&temp_dir);
        let vscode_dir = temp_dir.join(VSCODE_DIR_NAME);
        fs::create_dir_all(&vscode_dir).expect("create .vscode dir");
        fs::write(
            vscode_dir.join(GLOSSARY_FILE_NAME),
            r#"{"doNotTranslate":["RsTrans","  "],"terms":{"blank":"   ","valid":"  有效  "}}"#,
        )
        .expect("write vscode glossary");

        let mut base = GlossaryConfig::default();
        base.do_not_translate.push(" RsTrans ".to_owned());

        let roots = vec![temp_dir.to_string_lossy().into_owned()];
        let merged = merge_workspace_glossaries(&base, &roots);

        assert_eq!(merged.do_not_translate.len(), 1);
        assert!(!merged.terms.contains_key("blank"));
        assert_eq!(merged.terms.get("valid").map(String::as_str), Some("有效"));

        let _ = fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn ignores_missing_and_oversized_glossary_files() {
        let dir_name = format!("rstrans_glossary_oversized_{}", std::process::id());
        let temp_dir = std::env::temp_dir().join(dir_name);
        let _ = fs::remove_dir_all(&temp_dir);
        let vscode_dir = temp_dir.join(VSCODE_DIR_NAME);
        fs::create_dir_all(&vscode_dir).expect("create .vscode dir");

        // Write a file exceeding MAX_GLOSSARY_FILE_BYTES (1 MiB)
        let big = format!("{{\"terms\":{{\"k\":\"{}\"}}}}", "x".repeat(1_050_000));
        fs::write(vscode_dir.join(GLOSSARY_FILE_NAME), big).expect("write oversized glossary");

        let roots = vec![
            temp_dir.to_string_lossy().into_owned(),
            temp_dir
                .join("does_not_exist")
                .to_string_lossy()
                .into_owned(),
        ];
        let merged = merge_workspace_glossaries(&GlossaryConfig::default(), &roots);
        assert!(merged.terms.is_empty());

        let _ = fs::remove_dir_all(&temp_dir);
    }

    #[cfg(unix)]
    #[test]
    fn ignores_symlinked_glossary_file() {
        use std::os::unix::fs::symlink;

        let dir_name = format!("rstrans_glossary_symlink_{}", std::process::id());
        let temp_dir = std::env::temp_dir().join(dir_name);
        let _ = fs::remove_dir_all(&temp_dir);
        let vscode_dir = temp_dir.join(VSCODE_DIR_NAME);
        fs::create_dir_all(&vscode_dir).expect("create .vscode dir");

        let real_file = temp_dir.join("target.json");
        fs::write(&real_file, r#"{"terms":{"sym":"不应加载"}}"#).expect("write target");
        symlink(&real_file, vscode_dir.join(GLOSSARY_FILE_NAME)).expect("create symlink");

        let roots = vec![temp_dir.to_string_lossy().into_owned()];
        let merged = merge_workspace_glossaries(&GlossaryConfig::default(), &roots);
        assert!(!merged.terms.contains_key("sym"));

        let _ = fs::remove_dir_all(&temp_dir);
    }

    #[cfg(unix)]
    #[test]
    fn ignores_symlinked_vscode_directory_and_relative_root() {
        use std::os::unix::fs::symlink;

        let dir_name = format!("rstrans_glossary_symlink_dir_{}", std::process::id());
        let temp_dir = std::env::temp_dir().join(dir_name);
        let outside_dir = temp_dir.join("outside");
        let root_dir = temp_dir.join("root");
        let _ = fs::remove_dir_all(&temp_dir);
        fs::create_dir_all(&outside_dir).expect("create outside dir");
        fs::create_dir_all(&root_dir).expect("create root dir");
        fs::write(
            outside_dir.join(GLOSSARY_FILE_NAME),
            r#"{"terms":{"esc":"逃逸"}}"#,
        )
        .expect("write outside glossary");
        symlink(&outside_dir, root_dir.join(VSCODE_DIR_NAME)).expect("symlink .vscode dir");

        let roots = vec![
            root_dir.to_string_lossy().into_owned(),
            "relative/path".to_owned(),
            "   ".to_owned(),
        ];
        let merged = merge_workspace_glossaries(&GlossaryConfig::default(), &roots);
        assert!(!merged.terms.contains_key("esc"));

        let _ = fs::remove_dir_all(&temp_dir);
    }
}

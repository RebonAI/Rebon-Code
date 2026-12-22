//! Persist oversized tool outputs to a temporary directory so model-visible
//! tool results stay compact while full content remains readable on demand via
//! `Read(offset, limit)` or `Grep`.

use std::fs;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::SystemTime;

/// Maximum number of spilled tool-output files kept on disk before older ones
/// are swept.
const MAX_SPILLED_FILES: usize = 128;
/// Only scan the spill directory every N writes so the common path pays a
/// single file write.
const PRUNE_EVERY_N_WRITES: u64 = 16;

static WRITE_SEQUENCE: AtomicU64 = AtomicU64::new(1);

/// Directory where truncated tool outputs are spilled for on-demand inspection.
pub fn tool_outputs_dir() -> PathBuf {
    std::env::temp_dir().join("rebon").join("tool-outputs")
}

/// Whether `path` points to a file inside [`tool_outputs_dir`].
///
/// Used by read-only path-scope guards so a sub-agent or restricted turn can
/// inspect a spilled tool output with `Read`/`Grep` without widening its
/// writable roots.
pub fn is_spilled_tool_output_path(path: &Path) -> bool {
    is_path_strictly_inside(path, &tool_outputs_dir())
}

/// Write full `content` to a file under [`tool_outputs_dir`] and return its
/// path. Returns `None` on I/O failure so callers degrade cleanly to inline
/// truncation.
pub fn spill_tool_output(call_id: Option<&str>, label: &str, content: &str) -> Option<PathBuf> {
    spill_tool_output_in_dir(
        &tool_outputs_dir(),
        call_id,
        label,
        content,
        MAX_SPILLED_FILES,
    )
}

fn spill_tool_output_in_dir(
    dir: &Path,
    call_id: Option<&str>,
    label: &str,
    content: &str,
    max_files: usize,
) -> Option<PathBuf> {
    if content.is_empty() {
        return None;
    }
    fs::create_dir_all(dir).ok()?;

    let seq = WRITE_SEQUENCE.fetch_add(1, Ordering::Relaxed);
    let stem = match call_id.map(str::trim).filter(|id| !id.is_empty()) {
        Some(id) => sanitize_filename_segment(id, 48),
        None => format!("pid-{}-{seq}", std::process::id()),
    };
    let label = sanitize_filename_segment(label, 24);
    let base_name = if label.is_empty() {
        stem.clone()
    } else {
        format!("{stem}-{label}")
    };

    let mut path = dir.join(format!("{base_name}.log"));
    if path.exists() {
        path = dir.join(format!("{base_name}-{seq}.log"));
    }

    fs::write(&path, content).ok()?;

    if max_files > 0 && seq % PRUNE_EVERY_N_WRITES == 0 {
        let _ = prune_oldest_spilled_files(dir, max_files);
    }

    Some(path)
}

fn sanitize_filename_segment(raw: &str, max_chars: usize) -> String {
    let mut out = String::with_capacity(raw.len().min(max_chars));
    for ch in raw.chars() {
        if out.len() >= max_chars {
            break;
        }
        if ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-') {
            out.push(ch);
        } else {
            out.push('_');
        }
    }
    out.trim_matches('_').to_string()
}

fn prune_oldest_spilled_files(dir: &Path, max_files: usize) -> std::io::Result<()> {
    let mut files: Vec<(SystemTime, PathBuf)> = Vec::new();
    for entry in fs::read_dir(dir)? {
        let Ok(entry) = entry else {
            continue;
        };
        let path = entry.path();
        if path.extension().and_then(|ext| ext.to_str()) != Some("log") {
            continue;
        }
        let modified = entry
            .metadata()
            .and_then(|meta| meta.modified())
            .unwrap_or(SystemTime::UNIX_EPOCH);
        files.push((modified, path));
    }
    if files.len() <= max_files {
        return Ok(());
    }
    files.sort_by_key(|(modified, _)| *modified);
    let to_remove = files.len() - max_files;
    for (_, path) in files.into_iter().take(to_remove) {
        let _ = fs::remove_file(path);
    }
    Ok(())
}

fn is_path_strictly_inside(path: &Path, root: &Path) -> bool {
    let resolved_root = fs::canonicalize(root).unwrap_or_else(|_| lexical_normalize(root));
    let resolved_path = fs::canonicalize(path).unwrap_or_else(|_| lexical_normalize(path));

    let root_norm = normalize_for_prefix_compare(&resolved_root);
    let path_norm = normalize_for_prefix_compare(&resolved_path);
    if root_norm.is_empty() || path_norm.len() <= root_norm.len() {
        return false;
    }
    path_norm
        .strip_prefix(&root_norm)
        .is_some_and(|rest| rest.starts_with('/') && rest.len() > 1)
}

fn lexical_normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

fn normalize_for_prefix_compare(path: &Path) -> String {
    let raw = path.to_string_lossy().replace('\\', "/");
    let stripped = raw
        .strip_prefix("//?/")
        .or_else(|| raw.strip_prefix("//./"))
        .unwrap_or(&raw);
    let trimmed = stripped.trim_end_matches('/');
    if cfg!(windows) {
        trimmed.to_ascii_lowercase()
    } else {
        trimmed.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spill_writes_full_content_and_avoids_overwriting_existing_file() {
        let dir = tempfile::tempdir().unwrap();
        let first = spill_tool_output_in_dir(dir.path(), Some("call/1:a"), "stdout", "hello", 16)
            .expect("first spill succeeds");
        let second = spill_tool_output_in_dir(dir.path(), Some("call/1:a"), "stdout", "world", 16)
            .expect("second spill succeeds");

        assert_ne!(first, second);
        assert_eq!(fs::read_to_string(&first).unwrap(), "hello");
        assert_eq!(fs::read_to_string(&second).unwrap(), "world");
    }

    #[test]
    fn strictly_inside_check_accepts_spilled_files_and_rejects_traversal() {
        let root = tempfile::tempdir().unwrap();
        let inside = root.path().join("call-1-stdout.log");
        fs::write(&inside, "data").unwrap();
        let escaped = root.path().join("..").join("outside.log");

        assert!(is_path_strictly_inside(&inside, root.path()));
        assert!(!is_path_strictly_inside(root.path(), root.path()));
        assert!(!is_path_strictly_inside(&escaped, root.path()));
    }

    #[test]
    fn prune_oldest_spilled_files_enforces_retention_cap() {
        let dir = tempfile::tempdir().unwrap();
        for i in 0..5 {
            let file = dir.path().join(format!("item-{i}.log"));
            fs::write(&file, format!("content-{i}")).unwrap();
        }
        prune_oldest_spilled_files(dir.path(), 3).unwrap();
        let remaining = fs::read_dir(dir.path()).unwrap().count();
        assert_eq!(remaining, 3);
    }
}

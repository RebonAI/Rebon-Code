//! Durable memory save/delete service for scoped user/repo memory.
#![allow(missing_docs)]

use std::fs;
use std::path::{Component, Path, PathBuf};

use rebon_instructions::frontmatter::parse_frontmatter;
use rebon_session::memory_paths::{self, ENTRYPOINT_NAME, MemoryScope};

const INVALID_SCOPE_MESSAGE: &str = "storage scope must be `user` or `repo`; `task`, `session`, `coordinator`, and `project` are not durable storage scopes. Use scope `repo` with type `project` for project memories.";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SaveMemoryAction {
    Upsert,
    Delete,
}

impl SaveMemoryAction {
    pub fn parse(raw: &str) -> Result<Self, SaveMemoryError> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "upsert" => Ok(Self::Upsert),
            "delete" => Ok(Self::Delete),
            other => Err(SaveMemoryError::Validation(format!(
                "unsupported action `{other}`; expected `upsert` or `delete`"
            ))),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Upsert => "upsert",
            Self::Delete => "delete",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MemoryContentType {
    User,
    Feedback,
    Project,
    Reference,
}

impl MemoryContentType {
    pub fn parse(raw: &str) -> Result<Self, SaveMemoryError> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "user" => Ok(Self::User),
            "feedback" => Ok(Self::Feedback),
            "project" => Ok(Self::Project),
            "reference" => Ok(Self::Reference),
            other => Err(SaveMemoryError::Validation(format!(
                "unsupported memory type `{other}`; expected `user`, `feedback`, `project`, or `reference`"
            ))),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Feedback => "feedback",
            Self::Project => "project",
            Self::Reference => "reference",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MemorySource {
    ExplicitUserRequest,
    DurableFeedback,
    CoordinatorSynthesis,
    AssistantInferred,
    ForgetRequest,
    /// Kept by the background capture pass, not by a tool call.
    AutoCapture,
}

impl MemorySource {
    pub fn parse(raw: &str) -> Result<Self, SaveMemoryError> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "explicit_user_request" => Ok(Self::ExplicitUserRequest),
            "durable_feedback" => Ok(Self::DurableFeedback),
            "coordinator_synthesis" => Ok(Self::CoordinatorSynthesis),
            "assistant_inferred" => Ok(Self::AssistantInferred),
            "forget_request" => Ok(Self::ForgetRequest),
            "auto_capture" => Ok(Self::AutoCapture),
            other => Err(SaveMemoryError::Validation(format!(
                "unsupported source `{other}`; expected one of explicit_user_request, durable_feedback, coordinator_synthesis, assistant_inferred, forget_request"
            ))),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::ExplicitUserRequest => "explicit_user_request",
            Self::DurableFeedback => "durable_feedback",
            Self::CoordinatorSynthesis => "coordinator_synthesis",
            Self::AssistantInferred => "assistant_inferred",
            Self::ForgetRequest => "forget_request",
            Self::AutoCapture => "auto_capture",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SaveMemoryRequest {
    pub action: SaveMemoryAction,
    pub scope: MemoryScope,
    pub memory_type: Option<MemoryContentType>,
    pub title: Option<String>,
    pub description: Option<String>,
    pub content: Option<String>,
    pub source: Option<MemorySource>,
    pub reason: Option<String>,
    pub dedupe_key: Option<String>,
    pub target_file: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SaveMemoryOutcome {
    pub status: String,
    pub action: SaveMemoryAction,
    pub scope: MemoryScope,
    pub memory_path: Option<PathBuf>,
    pub index_path: PathBuf,
    pub message: String,
    pub dedupe_matched: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SaveMemoryError {
    Validation(String),
    Io(String),
}

impl std::fmt::Display for SaveMemoryError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Validation(message) | Self::Io(message) => f.write_str(message),
        }
    }
}

impl std::error::Error for SaveMemoryError {}

pub fn parse_scope(raw: &str) -> Result<MemoryScope, SaveMemoryError> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "user" => Ok(MemoryScope::User),
        "repo" => Ok(MemoryScope::Repo),
        "task" | "session" | "coordinator" | "project" => Err(SaveMemoryError::Validation(
            INVALID_SCOPE_MESSAGE.to_string(),
        )),
        other => Err(SaveMemoryError::Validation(format!(
            "unsupported storage scope `{other}`; {INVALID_SCOPE_MESSAGE}"
        ))),
    }
}

/// Save or delete a durable memory.
///
/// `cwd` is the directory repo memory is keyed by, and it is `None` for
/// scope `user`, which the config home keys on its own. Passing `None` with
/// scope `repo` is a validation error rather than a guess.
pub fn save_memory(
    cwd: Option<&str>,
    input: SaveMemoryRequest,
) -> Result<SaveMemoryOutcome, SaveMemoryError> {
    match input.action {
        SaveMemoryAction::Upsert => upsert_memory(cwd, input),
        SaveMemoryAction::Delete => delete_memory(cwd, input),
    }
}

pub fn delete_memory(
    cwd: Option<&str>,
    input: SaveMemoryRequest,
) -> Result<SaveMemoryOutcome, SaveMemoryError> {
    let memory_dir = memory_dir(cwd, input.scope)?;
    let index_path = memory_dir.join(ENTRYPOINT_NAME);

    let target = resolve_delete_target(&memory_dir, &input)?;
    if !target.exists() {
        let available = format_available_memories(&memory_dir);
        return Err(SaveMemoryError::Validation(format!(
            "memory file `{}` does not exist.{available}",
            target.display()
        )));
    }

    let target_file_name = target
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_string();
    fs::remove_file(&target).map_err(|err| SaveMemoryError::Io(err.to_string()))?;
    remove_index_entries(&index_path, &target_file_name)?;
    crate::vault_bridge::sync_delete_from_vault(
        cwd,
        input.scope,
        &target_file_name,
        input.reason.as_deref(),
    );

    Ok(SaveMemoryOutcome {
        status: "deleted".to_string(),
        action: SaveMemoryAction::Delete,
        scope: input.scope,
        memory_path: Some(target.clone()),
        index_path,
        message: format!("Deleted durable memory `{}`", target.display()),
        dedupe_matched: input.target_file.is_none(),
    })
}

fn upsert_memory(
    cwd: Option<&str>,
    input: SaveMemoryRequest,
) -> Result<SaveMemoryOutcome, SaveMemoryError> {
    let memory_type = input.memory_type.ok_or_else(|| {
        SaveMemoryError::Validation(
            "upsert requires `type` (user, feedback, project, or reference)".to_string(),
        )
    })?;
    let title = required_trimmed(input.title.as_deref(), "title")?;
    let description = required_trimmed(input.description.as_deref(), "description")?;
    let content = required_trimmed(input.content.as_deref(), "content")?;

    let memory_dir = memory_dir(cwd, input.scope)?;
    fs::create_dir_all(&memory_dir).map_err(|err| SaveMemoryError::Io(err.to_string()))?;
    let index_path = memory_dir.join(ENTRYPOINT_NAME);

    let generated_name = format!("{}-{}.md", memory_type.as_str(), slugify(&title));
    let requested_target = input
        .target_file
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let target_name = match requested_target {
        Some(raw) => {
            let name = validate_target_file(raw)?;
            if memory_dir.join(&name).is_file() {
                name
            } else if let Some(other_scope) = exists_in_other_scope(cwd, input.scope, &name) {
                // The file exists in the other scope (e.g. user vs repo): refuse
                // rather than silently creating a duplicate copy in the wrong scope.
                let available = format_available_memories(&memory_dir);
                return Err(SaveMemoryError::Validation(format!(
                    "`target_file` `{name}` names no memory in {} (it exists in `{}` scope instead). \
                     Use scope `{}` to update it, or leave `target_file` out to create a new memory here.{available}",
                    memory_dir.display(),
                    scope_as_str(other_scope),
                    scope_as_str(other_scope),
                )));
            } else {
                // Fallback for models that invent a `.md` filename when creating a
                // new memory: reuse an existing dedupe match if one exists, else
                // create the new memory under the validated filename.
                match find_dedupe_match(&memory_dir, input.dedupe_key.as_deref(), &title, &name)? {
                    DedupeMatch::None => name,
                    DedupeMatch::One(existing) => existing,
                    DedupeMatch::Many(matches) => {
                        return Err(SaveMemoryError::Validation(format!(
                            "ambiguous duplicate memories matched: {}; provide an existing target_file",
                            matches.join(", ")
                        )));
                    }
                }
            }
        }
        None => match find_dedupe_match(
            &memory_dir,
            input.dedupe_key.as_deref(),
            &title,
            &generated_name,
        )? {
            DedupeMatch::None => generated_name.clone(),
            DedupeMatch::One(name) => name,
            DedupeMatch::Many(matches) => {
                return Err(SaveMemoryError::Validation(format!(
                    "ambiguous duplicate memories matched: {}; provide target_file",
                    matches.join(", ")
                )));
            }
        },
    };
    let dedupe_matched = memory_dir.join(&target_name).exists();
    let memory_path = memory_dir.join(&target_name);
    ensure_child(&memory_dir, &memory_path)?;

    let markdown = render_memory_file(
        &title,
        &description,
        memory_type,
        input.scope,
        input.dedupe_key.as_deref(),
        input.source,
        &content,
    );
    fs::write(&memory_path, markdown).map_err(|err| SaveMemoryError::Io(err.to_string()))?;
    upsert_index_entry(&index_path, &target_name, &title, &description)?;
    crate::vault_bridge::sync_upsert_to_vault(
        cwd,
        input.scope,
        memory_type,
        &title,
        &description,
        &content,
        input.source,
        input.reason.as_deref(),
        &target_name,
    );

    Ok(SaveMemoryOutcome {
        status: if dedupe_matched { "updated" } else { "created" }.to_string(),
        action: SaveMemoryAction::Upsert,
        scope: input.scope,
        memory_path: Some(memory_path.clone()),
        index_path,
        message: format!(
            "Saved durable memory `{title}` to `{}`",
            memory_path.display()
        ),
        dedupe_matched,
    })
}

/// The memory directory for a scope.
///
/// User memory is keyed by the config home, so it needs no cwd; repo memory is
/// keyed by a directory, so it does. Asking for the latter without one is a
/// validation error rather than a silent fallback to whatever the process
/// happens to be running in.
fn memory_dir(cwd: Option<&str>, scope: MemoryScope) -> Result<PathBuf, SaveMemoryError> {
    let cwd = match scope {
        MemoryScope::User => None,
        MemoryScope::Repo => Some(cwd.ok_or_else(|| {
            SaveMemoryError::Validation(
                "scope `repo` needs the project directory to key its memory by".to_string(),
            )
        })?),
    };
    memory_paths::memory_dir_for_scope(scope, cwd).ok_or_else(|| {
        SaveMemoryError::Validation(
            "could not resolve memory directory for requested scope".to_string(),
        )
    })
}

fn resolve_delete_target(
    memory_dir: &Path,
    input: &SaveMemoryRequest,
) -> Result<PathBuf, SaveMemoryError> {
    if let Some(raw) = input
        .target_file
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return Ok(memory_dir.join(validate_target_file(raw)?));
    }

    let title = input
        .title
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if input
        .dedupe_key
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .is_none()
        && title.is_none()
    {
        return Err(SaveMemoryError::Validation(
            "delete requires `target_file`, `dedupe_key`, or `title`".to_string(),
        ));
    }

    match find_dedupe_match(
        memory_dir,
        input.dedupe_key.as_deref(),
        title.unwrap_or(""),
        "",
    )? {
        DedupeMatch::One(name) => Ok(memory_dir.join(name)),
        DedupeMatch::None => {
            let available = format_available_memories(memory_dir);
            Err(SaveMemoryError::Validation(format!(
                "no memory matched delete request.{available}"
            )))
        }
        DedupeMatch::Many(matches) => Err(SaveMemoryError::Validation(format!(
            "ambiguous delete matched multiple memories: {}; provide target_file",
            matches.join(", ")
        ))),
    }
}

/// Checks whether `file_name` already exists in the opposite durable scope
/// (user vs repo) for the same `cwd`, indicating a likely scope mix-up.
fn exists_in_other_scope(
    cwd: Option<&str>,
    scope: MemoryScope,
    file_name: &str,
) -> Option<MemoryScope> {
    let other = match scope {
        MemoryScope::User => MemoryScope::Repo,
        MemoryScope::Repo => MemoryScope::User,
    };
    let other_dir = match other {
        MemoryScope::User => memory_paths::memory_dir_for_scope(MemoryScope::User, None)?,
        MemoryScope::Repo => memory_paths::memory_dir_for_scope(MemoryScope::Repo, cwd)?,
    };
    other_dir.join(file_name).is_file().then_some(other)
}

/// Lists existing `.md` memory basenames in `memory_dir` (excluding `MEMORY.md`)
/// so validation errors guide the caller directly to real filenames.
pub(crate) fn list_memory_files(memory_dir: &Path) -> Vec<String> {
    let Ok(entries) = fs::read_dir(memory_dir) else {
        return Vec::new();
    };
    let mut names: Vec<String> = entries
        .filter_map(|entry| entry.ok().map(|e| e.path()))
        .filter(|path| path.is_file())
        .filter_map(|path| path.file_name()?.to_str().map(str::to_string))
        .filter(|name| !name.eq_ignore_ascii_case(ENTRYPOINT_NAME) && name.ends_with(".md"))
        .collect();
    names.sort();
    names
}

pub(crate) fn format_available_memories(memory_dir: &Path) -> String {
    const MAX_LISTED: usize = 10;
    let names = list_memory_files(memory_dir);
    if names.is_empty() {
        return " No memories are saved in this scope yet.".to_string();
    }
    let shown: Vec<&str> = names.iter().take(MAX_LISTED).map(String::as_str).collect();
    let suffix = if names.len() > MAX_LISTED {
        format!(" (+{} more)", names.len() - MAX_LISTED)
    } else {
        String::new()
    };
    format!(" Existing memories here: {}{suffix}.", shown.join(", "))
}

enum DedupeMatch {
    None,
    One(String),
    Many(Vec<String>),
}

fn find_dedupe_match(
    memory_dir: &Path,
    dedupe_key: Option<&str>,
    title: &str,
    generated_name: &str,
) -> Result<DedupeMatch, SaveMemoryError> {
    let dedupe_key = dedupe_key.map(str::trim).filter(|s| !s.is_empty());
    let title = title.trim();
    let mut matches = Vec::new();

    if memory_dir.exists() {
        for entry in fs::read_dir(memory_dir).map_err(|err| SaveMemoryError::Io(err.to_string()))? {
            let entry = entry.map_err(|err| SaveMemoryError::Io(err.to_string()))?;
            let path = entry.path();
            let Some(name) = path.file_name().and_then(|s| s.to_str()) else {
                continue;
            };
            if name == ENTRYPOINT_NAME || !name.ends_with(".md") || !path.is_file() {
                continue;
            }
            let raw = fs::read_to_string(&path).unwrap_or_default();
            let frontmatter = parse_frontmatter(&raw).frontmatter;
            let mut matched = false;
            if let Some(key) = dedupe_key {
                matched |= frontmatter
                    .fields
                    .get("dedupe_key")
                    .is_some_and(|v| v == key);
            }
            if !title.is_empty() {
                matched |= frontmatter.name().is_some_and(|v| v == title);
            }
            if matched {
                matches.push(name.to_string());
            }
        }
    }

    if !generated_name.is_empty() && memory_dir.join(generated_name).exists() {
        let generated = generated_name.to_string();
        if !matches.iter().any(|m| m == &generated) {
            matches.push(generated);
        }
    }

    matches.sort();
    matches.dedup();
    Ok(match matches.len() {
        0 => DedupeMatch::None,
        1 => DedupeMatch::One(matches.remove(0)),
        _ => DedupeMatch::Many(matches),
    })
}

fn required_trimmed(value: Option<&str>, field: &str) -> Result<String, SaveMemoryError> {
    let value = value.unwrap_or("").trim();
    if value.is_empty() {
        Err(SaveMemoryError::Validation(format!(
            "upsert requires non-empty `{field}`"
        )))
    } else {
        Ok(value.to_string())
    }
}

/// A file name that names one memory inside a memory directory: a `.md`
/// basename, and nothing else.
///
/// The one rule for a name that names a single memory, so `SaveMemory`'s
/// `target_file` and `ReadMemory`'s `file` cannot drift apart. It says
/// nothing about the index, because the two sides ask for the index
/// differently: a writer must not name `MEMORY.md`
/// ([`validate_target_file`] rejects it), while a reader asks for the index
/// by leaving the name out.
pub fn validate_memory_file_name(raw: &str) -> Result<String, SaveMemoryError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(SaveMemoryError::Validation(
            "memory file name must not be empty".to_string(),
        ));
    }
    if !trimmed.ends_with(".md") {
        return Err(SaveMemoryError::Validation(
            "memory file name must end with .md".to_string(),
        ));
    }
    if trimmed.contains('/') || trimmed.contains('\\') || trimmed.contains("..") {
        return Err(SaveMemoryError::Validation(
            "memory file name must be a basename only with no path separators or `..`".to_string(),
        ));
    }
    if trimmed.starts_with("//") || trimmed.starts_with("\\\\") || has_windows_drive_prefix(trimmed)
    {
        return Err(SaveMemoryError::Validation(
            "memory file name must not be absolute, UNC, or Windows drive-prefixed".to_string(),
        ));
    }
    if Path::new(trimmed)
        .components()
        .any(|component| !matches!(component, Component::Normal(_)))
    {
        return Err(SaveMemoryError::Validation(
            "memory file name must be a simple basename".to_string(),
        ));
    }
    Ok(trimmed.to_string())
}

/// [`validate_memory_file_name`], plus the one rule that belongs to writing
/// alone: a memory is not the index it is listed in.
pub fn validate_target_file(raw: &str) -> Result<String, SaveMemoryError> {
    let name = validate_memory_file_name(raw)?;
    if name.eq_ignore_ascii_case(ENTRYPOINT_NAME) {
        return Err(SaveMemoryError::Validation(
            "target_file must not be MEMORY.md (case-insensitive)".to_string(),
        ));
    }
    Ok(name)
}

fn has_windows_drive_prefix(value: &str) -> bool {
    let bytes = value.as_bytes();
    bytes.len() >= 2 && bytes[1] == b':' && bytes[0].is_ascii_alphabetic()
}

fn ensure_child(parent: &Path, child: &Path) -> Result<(), SaveMemoryError> {
    let joined = normalize_path(child);
    let parent = normalize_path(parent);
    if joined.parent() == Some(parent.as_path()) {
        Ok(())
    } else {
        Err(SaveMemoryError::Validation(
            "resolved memory path escaped memory directory".to_string(),
        ))
    }
}

fn normalize_path(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            _ => out.push(component.as_os_str()),
        }
    }
    out
}

fn render_memory_file(
    title: &str,
    description: &str,
    memory_type: MemoryContentType,
    scope: MemoryScope,
    dedupe_key: Option<&str>,
    source: Option<MemorySource>,
    content: &str,
) -> String {
    let mut out = String::new();
    out.push_str("---\n");
    out.push_str(&format_yaml_field("name", title));
    out.push_str(&format_yaml_field("description", description));
    out.push_str(&format!("type: {}\n", memory_type.as_str()));
    out.push_str(&format!("scope: {}\n", scope_as_str(scope)));
    if let Some(key) = dedupe_key.map(str::trim).filter(|s| !s.is_empty()) {
        out.push_str(&format_yaml_field("dedupe_key", key));
    }
    if let Some(source) = source {
        out.push_str(&format!("source: {}\n", source.as_str()));
    }
    out.push_str("---\n\n");
    out.push_str(content.trim());
    out.push('\n');
    out
}

fn format_yaml_field(key: &str, value: &str) -> String {
    format!("{key}: {}\n", yaml_single_quoted_scalar(value))
}

fn yaml_single_quoted_scalar(value: &str) -> String {
    let normalized = value.split_whitespace().collect::<Vec<_>>().join(" ");
    format!("'{}'", normalized.replace('\'', "''").trim())
}

fn scope_as_str(scope: MemoryScope) -> &'static str {
    match scope {
        MemoryScope::User => "user",
        MemoryScope::Repo => "repo",
    }
}

/// The file-name part a title gives. A title with letters a file name does
/// not keep — Chinese, accented — also gets a short hash of itself: without
/// it every all-Chinese title came out `memory`, and `proj-a 发布规则` and
/// `proj-a 测试命令` both `proj-a`, so the second upsert overwrote the first.
/// ASCII titles keep the names they always had, and a memory saved under an
/// older name is still found by its title.
fn slugify(title: &str) -> String {
    let mut slug = String::new();
    let mut last_dash = false;
    let mut dropped_letters = false;
    for ch in title.chars().flat_map(char::to_lowercase) {
        if ch.is_ascii_alphanumeric() {
            slug.push(ch);
            last_dash = false;
        } else {
            dropped_letters |= ch.is_alphanumeric();
            if !last_dash {
                slug.push('-');
                last_dash = true;
            }
        }
    }
    let slug = slug.trim_matches('-');
    let base = if slug.is_empty() { "memory" } else { slug };
    if dropped_letters {
        format!("{base}-{:08x}", title_hash(title.trim()) as u32)
    } else {
        base.to_string()
    }
}

/// FNV-1a over the title's bytes: stable across builds and platforms, which
/// the standard hasher does not promise, so a title names the same file
/// every time.
fn title_hash(title: &str) -> u64 {
    title.bytes().fold(0xcbf2_9ce4_8422_2325, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x0000_0100_0000_01b3)
    })
}

fn upsert_index_entry(
    index_path: &Path,
    file_name: &str,
    title: &str,
    description: &str,
) -> Result<(), SaveMemoryError> {
    if let Some(parent) = index_path.parent() {
        fs::create_dir_all(parent).map_err(|err| SaveMemoryError::Io(err.to_string()))?;
    }
    let new_line = format!("- [{title}]({file_name}) — {description}");
    let old = fs::read_to_string(index_path).unwrap_or_default();
    let mut lines = Vec::new();
    let mut replaced = false;
    for line in old.lines() {
        if index_line_matches(line, file_name, title) {
            if !replaced {
                lines.push(new_line.clone());
                replaced = true;
            }
        } else {
            lines.push(line.to_string());
        }
    }
    if !replaced {
        lines.push(new_line);
    }
    let mut content = lines.join("\n");
    content.push('\n');
    fs::write(index_path, content).map_err(|err| SaveMemoryError::Io(err.to_string()))
}

fn remove_index_entries(index_path: &Path, file_name: &str) -> Result<(), SaveMemoryError> {
    let old = match fs::read_to_string(index_path) {
        Ok(content) => content,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(err) => return Err(SaveMemoryError::Io(err.to_string())),
    };
    let mut content = old
        .lines()
        .filter(|line| !line.contains(&format!("]({file_name})")))
        .map(str::to_string)
        .collect::<Vec<_>>()
        .join("\n");
    if !content.is_empty() {
        content.push('\n');
    }
    fs::write(index_path, content).map_err(|err| SaveMemoryError::Io(err.to_string()))
}

fn index_line_matches(line: &str, file_name: &str, title: &str) -> bool {
    line.contains(&format!("]({file_name})")) || line.starts_with(&format!("- [{title}]"))
}

#[cfg(test)]
mod tests {
    use super::*;

    struct EnvGuard {
        _temp: tempfile::TempDir,
        prev_home: Option<std::ffi::OsString>,
        prev_userprofile: Option<std::ffi::OsString>,
        prev_rebon_config_dir: Option<std::ffi::OsString>,
        config_home_path: PathBuf,
        _lock: std::sync::MutexGuard<'static, ()>,
    }

    impl EnvGuard {
        fn new() -> Self {
            let _lock = crate::memory::test_env::env_test_lock()
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            let temp = tempfile::tempdir().expect("temp home");
            let config_home_path = temp.path().join(".rebon-test");
            let prev_home = std::env::var_os("HOME");
            let prev_userprofile = std::env::var_os("USERPROFILE");
            let prev_rebon_config_dir = std::env::var_os("REBON_CONFIG_DIR");
            std::env::set_var("HOME", temp.path());
            std::env::set_var("USERPROFILE", temp.path());
            std::env::set_var("REBON_CONFIG_DIR", &config_home_path);
            Self {
                _temp: temp,
                prev_home,
                prev_userprofile,
                prev_rebon_config_dir,
                config_home_path,
                _lock,
            }
        }
    }

    impl Drop for EnvGuard {
        fn drop(&mut self) {
            match self.prev_rebon_config_dir.take() {
                Some(v) => std::env::set_var("REBON_CONFIG_DIR", v),
                None => std::env::remove_var("REBON_CONFIG_DIR"),
            }
            match self.prev_home.take() {
                Some(v) => std::env::set_var("HOME", v),
                None => std::env::remove_var("HOME"),
            }
            match self.prev_userprofile.take() {
                Some(v) => std::env::set_var("USERPROFILE", v),
                None => std::env::remove_var("USERPROFILE"),
            }
        }
    }

    fn upsert(scope: MemoryScope, title: &str) -> SaveMemoryRequest {
        SaveMemoryRequest {
            action: SaveMemoryAction::Upsert,
            scope,
            memory_type: Some(MemoryContentType::User),
            title: Some(title.to_string()),
            description: Some("one-line hook".to_string()),
            content: Some("Durable body".to_string()),
            source: Some(MemorySource::ExplicitUserRequest),
            reason: None,
            dedupe_key: Some("stable-key".to_string()),
            target_file: None,
        }
    }

    #[test]
    fn creates_user_scope_memory_file_and_index() {
        let env = EnvGuard::new();
        let outcome = save_memory(Some("/repo"), upsert(MemoryScope::User, "User Pref")).unwrap();
        let path = outcome.memory_path.unwrap();
        assert_eq!(
            path,
            env.config_home_path.join("memory/user/user-user-pref.md")
        );
        let content = fs::read_to_string(&path).unwrap();
        assert!(content.contains("name: 'User Pref'"));
        assert!(content.contains("scope: user"));
        assert!(content.contains("source: explicit_user_request"));
        let index = fs::read_to_string(outcome.index_path).unwrap();
        assert_eq!(index, "- [User Pref](user-user-pref.md) — one-line hook\n");
    }

    /// `target_file` updates a memory the scope has; a name it does not have
    /// is refused rather than written as a new file beside the real one.
    #[test]
    fn target_file_must_name_a_memory_the_scope_has() {
        let _env = EnvGuard::new();
        let created = save_memory(Some("/repo"), upsert(MemoryScope::User, "User Pref")).unwrap();
        let name = created
            .memory_path
            .unwrap()
            .file_name()
            .unwrap()
            .to_string_lossy()
            .to_string();
        let mut update = upsert(MemoryScope::User, "User Pref");
        update.target_file = Some(name.clone());
        update.content = Some("Updated body".to_string());
        assert_eq!(
            save_memory(Some("/repo"), update).unwrap().status,
            "updated"
        );

        let mut elsewhere = upsert(MemoryScope::Repo, "User Pref");
        elsewhere.target_file = Some(name);
        let error = save_memory(Some("/some/project"), elsewhere).unwrap_err();
        assert!(error.to_string().contains("names no memory"), "{error}");
        assert!(error.to_string().contains("`user` scope"), "{error}");
    }

    /// When a model passes a brand-new `target_file` basename that exists in
    /// neither scope, upsert falls back to creating the memory (or updating a
    /// matching title/dedupe entry) instead of failing the turn.
    #[test]
    fn upsert_with_brand_new_target_file_creates_memory_as_fallback() {
        let env = EnvGuard::new();
        let mut req = upsert(MemoryScope::Repo, "Verve Browser Redesign");
        req.memory_type = Some(MemoryContentType::Project);
        req.dedupe_key = None;
        req.target_file = Some("verve-browser-redesign.md".to_string());

        let created = save_memory(Some("/some/project"), req).unwrap();
        assert_eq!(created.status, "created");
        assert!(!created.dedupe_matched);
        let path = created.memory_path.unwrap();
        assert_eq!(path.file_name().unwrap(), "verve-browser-redesign.md");
        assert!(path.starts_with(env.config_home_path.join("projects")));

        // Updating with the same title and another invented filename reuses the
        // existing memory instead of duplicating it.
        let mut second = upsert(MemoryScope::Repo, "Verve Browser Redesign");
        second.memory_type = Some(MemoryContentType::Project);
        second.dedupe_key = None;
        second.target_file = Some("verve-browser-redesign-v2.md".to_string());
        second.content = Some("Updated plan".to_string());
        let updated = save_memory(Some("/some/project"), second).unwrap();
        assert_eq!(updated.status, "updated");
        assert!(updated.dedupe_matched);
        assert_eq!(
            updated.memory_path.unwrap().file_name().unwrap(),
            "verve-browser-redesign.md"
        );
    }

    #[test]
    fn blank_target_file_is_treated_as_omitted() {
        let _env = EnvGuard::new();
        let mut req = upsert(MemoryScope::User, "Blank Target");
        req.target_file = Some("   ".to_string());
        let outcome = save_memory(Some("/repo"), req).unwrap();
        assert_eq!(outcome.status, "created");
        assert_eq!(
            outcome.memory_path.unwrap().file_name().unwrap(),
            "user-blank-target.md"
        );
    }

    /// Titles in Chinese no longer share a file: each names its own, the same
    /// title names the same one again, and a memory saved under the old
    /// name is still found by its title.
    #[test]
    fn chinese_titles_each_keep_their_own_file() {
        let env = EnvGuard::new();
        let save = |title: &str, content: &str| {
            let mut req = upsert(MemoryScope::User, title);
            req.memory_type = Some(MemoryContentType::Feedback);
            req.dedupe_key = None;
            req.content = Some(content.to_string());
            save_memory(Some("/repo"), req).unwrap()
        };
        let rules = save("proj-a 发布规则", "发布走 PR");
        let tests = save("proj-a 测试命令", "cargo nextest run");
        let prefs = save("用户偏好", "中文回答");
        let rules_path = rules.memory_path.unwrap();
        let tests_path = tests.memory_path.unwrap();
        let prefs_path = prefs.memory_path.unwrap();
        assert_ne!(rules_path, tests_path);
        assert!(
            rules_path
                .file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("feedback-proj-a-")
        );
        assert!(
            prefs_path
                .file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("feedback-memory-")
        );
        assert!(
            fs::read_to_string(&rules_path)
                .unwrap()
                .contains("发布走 PR")
        );
        assert!(
            fs::read_to_string(&tests_path)
                .unwrap()
                .contains("cargo nextest run")
        );

        let again = save("proj-a 测试命令", "cargo nextest run --workspace");
        assert_eq!(again.memory_path.unwrap(), tests_path);
        assert_eq!(again.status, "updated");

        // Saved before the hash, under the bare name: found by its title.
        let dir = env.config_home_path.join("memory/user");
        fs::write(
            dir.join("feedback-memory.md"),
            "---\nname: '旧偏好'\ndescription: 'old'\ntype: feedback\nscope: user\n---\n\n旧内容\n",
        )
        .unwrap();
        let old = save("旧偏好", "新内容");
        assert_eq!(old.memory_path.unwrap(), dir.join("feedback-memory.md"));
        let index = fs::read_to_string(dir.join(ENTRYPOINT_NAME)).unwrap();
        assert_eq!(index.lines().count(), 4, "{index}");
        assert_eq!(slugify("Launch Plan"), "launch-plan");
        assert_eq!(
            slugify("Café rules"),
            format!("caf-rules-{:08x}", title_hash("Café rules") as u32)
        );
    }

    #[test]
    fn creates_repo_scope_project_type_memory() {
        let env = EnvGuard::new();
        let mut req = upsert(MemoryScope::Repo, "Launch Plan");
        req.memory_type = Some(MemoryContentType::Project);
        req.dedupe_key = None;
        let outcome = save_memory(Some("/definitely/not/a/repo"), req).unwrap();
        let path = outcome.memory_path.unwrap();
        assert!(path.starts_with(env.config_home_path.join("projects")));
        assert_eq!(path.file_name().unwrap(), "project-launch-plan.md");
        let content = fs::read_to_string(path).unwrap();
        assert!(content.contains("type: project"));
        assert!(content.contains("scope: repo"));
    }

    #[test]
    fn updating_same_title_or_dedupe_does_not_duplicate_index() {
        let _env = EnvGuard::new();
        save_memory(Some("/repo"), upsert(MemoryScope::User, "User Pref")).unwrap();
        let outcome = save_memory(Some("/repo"), upsert(MemoryScope::User, "User Pref")).unwrap();
        assert_eq!(outcome.status, "updated");
        let index = fs::read_to_string(outcome.index_path).unwrap();
        assert_eq!(index.lines().count(), 1);
    }

    #[test]
    fn rejects_non_durable_storage_scopes() {
        for scope in ["task", "session", "coordinator", "project"] {
            let err = parse_scope(scope).unwrap_err().to_string();
            assert!(err.contains("storage scope must be `user` or `repo`"));
        }
    }

    #[test]
    fn rejects_unsafe_target_files() {
        for target in [
            "../x.md",
            "dir/x.md",
            "dir\\x.md",
            "C:x.md",
            "MEMORY.md",
            "memory.md",
            "Memory.md",
            "MeMoRy.md",
            "x.txt",
        ] {
            assert!(
                validate_target_file(target).is_err(),
                "{target} should fail"
            );
        }
    }

    #[test]
    fn yaml_frontmatter_preserves_significant_scalars_for_dedupe() {
        let _env = EnvGuard::new();
        let mut req = upsert(MemoryScope::User, "Plan: alpha #1 [draft] {x}");
        req.description = Some("Use colon: value # literal [a] {b}".to_string());
        req.dedupe_key = Some("dedupe: key # one".to_string());

        let outcome = save_memory(Some("/repo"), req.clone()).unwrap();
        let raw = fs::read_to_string(outcome.memory_path.as_ref().unwrap()).unwrap();
        assert!(raw.contains("name: 'Plan: alpha #1 [draft] {x}'"));
        assert!(raw.contains("description: 'Use colon: value # literal [a] {b}'"));
        assert!(raw.contains("dedupe_key: 'dedupe: key # one'"));

        let parsed = parse_frontmatter(&raw).frontmatter;
        assert_eq!(parsed.name(), req.title.as_deref());
        assert_eq!(parsed.description(), req.description.as_deref());
        assert_eq!(parsed.fields.get("dedupe_key"), req.dedupe_key.as_ref());

        let updated = save_memory(Some("/repo"), req).unwrap();
        assert_eq!(updated.status, "updated");
    }

    #[test]
    fn yaml_frontmatter_preserves_quotes_and_backslashes() {
        let _env = EnvGuard::new();
        let mut req = upsert(MemoryScope::User, "Bob's \"quoted\" C:\\path\\file");
        req.description = Some("Keep \\slashes\\ and 'single' plus \"double\" quotes".to_string());
        req.dedupe_key = Some("key's \\path".to_string());

        let outcome = save_memory(Some("/repo"), req.clone()).unwrap();
        let raw = fs::read_to_string(outcome.memory_path.unwrap()).unwrap();
        assert!(raw.contains("name: 'Bob''s \"quoted\" C:\\path\\file'"));
        assert!(
            raw.contains("description: 'Keep \\slashes\\ and ''single'' plus \"double\" quotes'")
        );

        let parsed = parse_frontmatter(&raw).frontmatter;
        assert_eq!(parsed.name(), req.title.as_deref());
        assert_eq!(parsed.description(), req.description.as_deref());
        assert_eq!(parsed.fields.get("dedupe_key"), req.dedupe_key.as_ref());
    }

    #[test]
    fn yaml_frontmatter_preserves_leading_special_characters() {
        let _env = EnvGuard::new();
        for title in ["*anchor", "- list item", "# heading", "[link]", "{flow}"] {
            let req = upsert(MemoryScope::User, title);
            let outcome = save_memory(Some("/repo"), req.clone()).unwrap();
            let raw = fs::read_to_string(outcome.memory_path.unwrap()).unwrap();
            assert!(raw.contains(&format!("name: '{title}'")));
            assert_eq!(parse_frontmatter(&raw).frontmatter.name(), Some(title));
        }
    }

    #[test]
    fn yaml_frontmatter_normalizes_newlines_deterministically() {
        let _env = EnvGuard::new();
        let mut req = upsert(MemoryScope::User, "Line one\nLine two\r\nLine three");
        req.description = Some("Desc one\n\nDesc two".to_string());
        req.dedupe_key = Some("key one\nkey two".to_string());

        let outcome = save_memory(Some("/repo"), req).unwrap();
        let raw = fs::read_to_string(outcome.memory_path.unwrap()).unwrap();
        let parsed = parse_frontmatter(&raw).frontmatter;
        assert_eq!(parsed.name(), Some("Line one Line two Line three"));
        assert_eq!(parsed.description(), Some("Desc one Desc two"));
        assert_eq!(
            parsed.fields.get("dedupe_key").map(String::as_str),
            Some("key one key two")
        );
    }

    #[test]
    fn deleting_target_file_removes_index_entry() {
        let _env = EnvGuard::new();
        let outcome = save_memory(Some("/repo"), upsert(MemoryScope::User, "User Pref")).unwrap();
        let path = outcome.memory_path.clone().unwrap();
        let delete = SaveMemoryRequest {
            action: SaveMemoryAction::Delete,
            scope: MemoryScope::User,
            memory_type: None,
            title: None,
            description: None,
            content: None,
            source: Some(MemorySource::ForgetRequest),
            reason: Some("forget requested".to_string()),
            dedupe_key: None,
            target_file: Some("user-user-pref.md".to_string()),
        };
        let deleted = save_memory(Some("/repo"), delete).unwrap();
        assert_eq!(deleted.status, "deleted");
        assert!(!path.exists());
        assert_eq!(fs::read_to_string(outcome.index_path).unwrap(), "");
    }
}

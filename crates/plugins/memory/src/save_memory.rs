use crate::memory::save::{
    parse_scope, save_memory, MemoryContentType, MemorySource, SaveMemoryAction, SaveMemoryRequest,
};
use async_trait::async_trait;
use rebon_session::memory_paths::MemoryScope;
use rebon_tool::{Tool, ToolContext};
use rebon_tools_core::{
    validation_outcome_from, PermissionDecision, ToolError, ToolId, ToolInputSchema, ToolResult,
    ValidationOutcome,
};
use serde_json::{json, Map, Value};

pub const SAVE_MEMORY_TOOL_NAME: &str = "SaveMemory";
const INVALID_INPUT_CODE: i64 = 400;

#[derive(Debug, Clone, Default)]
pub struct SaveMemoryTool;

#[async_trait]
impl Tool for SaveMemoryTool {
    fn id(&self) -> ToolId {
        ToolId::new(SAVE_MEMORY_TOOL_NAME)
    }

    fn aliases(&self) -> &'static [&'static str] {
        &["SaveMemoryTool"]
    }

    fn description(&self) -> &str {
        "Save or delete durable user/repo memory through a narrow, internally restricted primitive. \
         Use this for explicit durable preferences, feedback, project context, or references that should survive future sessions. \
         Do not use it for transient task state, scratchpad notes, worker progress, session state, or coordinator bookkeeping, \
         nor for what the repository already records (code patterns, git history and recent fixes, repair recipes, REBON.md content), even when asked. \
         Storage `scope` is only `user` or `repo`; content `type` is taxonomy (`user`, `feedback`, `project`, `reference`). \
         For a new memory (`action: \"upsert\"`), omit `target_file` (or pass null) — the filename is generated from `type` and `title`, \
         and an existing memory with the same `title` or `dedupe_key` is updated automatically. \
         Only pass `target_file` (a bare `.md` filename from MEMORY.md, never a path or `MEMORY.md`) when updating or deleting a specific existing memory file."
    }

    fn model_description(&self) -> &str {
        if rebon_tool::legacy_prompt_profile() {
            self.description()
        } else {
            LEAN_DESCRIPTION
        }
    }

    fn model_input_schema(&self) -> ToolInputSchema {
        if rebon_tool::legacy_prompt_profile() {
            self.input_schema()
        } else {
            lean_schema()
        }
    }

    fn input_schema(&self) -> ToolInputSchema {
        json!({
            "type": "object",
            "properties": {
                "action": {
                    "type": "string",
                    "enum": ["upsert", "delete"],
                    "description": "Whether to save/update (`upsert`) or remove (`delete`) a durable memory."
                },
                "scope": {
                    "type": "string",
                    "enum": ["user", "repo"],
                    "description": "Durable storage scope. Only `user` and `repo` are valid. Do not use task/session/coordinator/project as storage scopes; use scope `repo` with type `project` for project memories."
                },
                "type": {
                    "type": ["string", "null"],
                    "enum": ["user", "feedback", "project", "reference"],
                    "description": "Required for upsert; omit or pass null for delete. Content taxonomy, separate from storage scope."
                },
                "title": {
                    "type": ["string", "null"],
                    "description": "Required for upsert; optional for delete. Human-readable memory title."
                },
                "description": {
                    "type": ["string", "null"],
                    "description": "Required for upsert; omit or pass null for delete. One-line hook used in the MEMORY.md index."
                },
                "content": {
                    "type": ["string", "null"],
                    "description": "Required for upsert; omit or pass null for delete. Durable memory body."
                },
                "source": {
                    "type": ["string", "null"],
                    "enum": ["explicit_user_request", "durable_feedback", "coordinator_synthesis", "assistant_inferred", "forget_request"],
                    "description": "Optional source classification for why this memory change is being made."
                },
                "reason": {
                    "type": ["string", "null"],
                    "description": "Optional rationale explaining why this is durable or why it should be deleted."
                },
                "dedupe_key": {
                    "type": ["string", "null"],
                    "description": "Optional stable dedupe key. Exact matching frontmatter will update instead of creating a duplicate."
                },
                "target_file": {
                    "type": ["string", "null"],
                    "description": "Optional basename-only .md target (no path separators, `..`, or MEMORY.md). Omit or pass null when creating a new memory (filename is auto-generated from `type` and `title`); only set it to an existing filename from MEMORY.md when updating or deleting that specific file."
                },
                "project": {
                    "type": ["string", "null"],
                    "description": "Only with scope `repo`: the absolute path of a project whose memory this belongs in, when that is not the project this session runs in. Sessions working in that project read it. Omit it or pass null for the session's own project; never pass it with scope `user`."
                }
            },
            "required": ["action", "scope"],
            "additionalProperties": false
        })
    }

    fn is_destructive(&self, input: &Value) -> bool {
        input.get("action").and_then(Value::as_str) == Some("delete")
    }

    fn needs_permission(&self, _input: &Value) -> bool {
        false
    }

    async fn validate_input(
        &self,
        input: &Value,
        _context: &ToolContext,
    ) -> ToolResult<ValidationOutcome> {
        validation_outcome_from(parse_input(input))
    }

    async fn check_permissions(
        &self,
        input: &Value,
        _context: &ToolContext,
    ) -> ToolResult<PermissionDecision> {
        Ok(PermissionDecision::allow(input.clone()))
    }

    async fn call(&self, input: Value, context: &ToolContext) -> ToolResult<Value> {
        let ParsedInput { request, project } = parse_input(&input)?;
        let cwd = memory_cwd(request.scope, project.as_deref(), context.cwd())
            .map_err(|why| invalid(&self.id(), why))?;

        let outcome =
            save_memory(cwd.as_deref(), request).map_err(|err| ToolError::InvalidInput {
                tool: self.id(),
                reason: err.to_string(),
                error_code: Some(INVALID_INPUT_CODE),
            })?;

        let mut result = json!({
            "status": outcome.status,
            "action": outcome.action.as_str(),
            "scope": scope_as_str(outcome.scope),
            "memory_path": outcome.memory_path.as_ref().map(|p| p.to_string_lossy().into_owned()),
            "index_path": outcome.index_path.to_string_lossy().into_owned(),
            "message": outcome.message,
            "dedupe_matched": outcome.dedupe_matched,
        });

        if let Some(path) = outcome.memory_path.as_ref() {
            let path = path.to_string_lossy();
            let note = match cwd.as_deref() {
                Some(cwd) => {
                    crate::memory::update_notification::format_update_notification_from_env(
                        &path, cwd,
                    )
                }
                // User memory is keyed by the config home, so there is no
                // project directory to shorten the path against.
                None => crate::memory::update_notification::format_update_notification_without_cwd(
                    &path,
                ),
            };
            result["memoryNotification"] = Value::String(note);
        }

        Ok(result)
    }
}

/// Why `project` cannot name whose memory to use with `scope`, if it
/// cannot: it names a project's repo memory, so it needs scope `repo`, and
/// it must be an absolute path. `ReadMemory` takes it on the same terms.
pub(crate) fn project_problem(scope: MemoryScope, project: &str) -> Option<String> {
    if scope != MemoryScope::Repo {
        return Some(
            "`project` names a project's repo memory; use it only with scope `repo`".into(),
        );
    }
    if !std::path::Path::new(project).is_absolute() {
        return Some(format!("`project` must be an absolute path: {project}"));
    }
    None
}

/// The directory repo memory is keyed by: the project `project` names, which
/// must exist, or else the session's own.
///
/// Scope `user` needs neither, and returns `None`: user memory is keyed by the
/// config home, so a session without a cwd can still read and write it.
pub(crate) fn memory_cwd<'a>(
    scope: MemoryScope,
    project: Option<&'a str>,
    session_cwd: Option<&'a str>,
) -> Result<Option<&'a str>, String> {
    if scope != MemoryScope::Repo {
        return Ok(None);
    }
    match (project, session_cwd) {
        (Some(project), _) if !std::path::Path::new(project).is_dir() => {
            Err(format!("`project` is not a directory: {project}"))
        }
        (Some(project), _) => Ok(Some(project)),
        (None, Some(cwd)) => Ok(Some(cwd)),
        (None, None) => Err(
            "cwd_missing: scope `repo` keys its memory by a project directory; \
             pass `project` to name one"
                .into(),
        ),
    }
}

/// The request, and the project whose repo memory it goes to when that is
/// not the session's own.
struct ParsedInput {
    request: SaveMemoryRequest,
    project: Option<String>,
}

fn parse_input(input: &Value) -> ToolResult<ParsedInput> {
    let tool = ToolId::new(SAVE_MEMORY_TOOL_NAME);
    let object = input.as_object().ok_or_else(|| ToolError::InvalidInput {
        tool: tool.clone(),
        reason: "SaveMemory input must be an object".into(),
        error_code: Some(INVALID_INPUT_CODE),
    })?;

    let action = SaveMemoryAction::parse(&required_string(object, "action", &tool)?)
        .map_err(|err| invalid(&tool, err.to_string()))?;
    let scope = parse_scope(&required_string(object, "scope", &tool)?)
        .map_err(|err| invalid(&tool, err.to_string()))?;
    let memory_type = optional_string(object, "type", &tool)?
        .map(|raw| MemoryContentType::parse(&raw))
        .transpose()
        .map_err(|err| invalid(&tool, err.to_string()))?;
    let source = optional_string(object, "source", &tool)?
        .map(|raw| MemorySource::parse(&raw))
        .transpose()
        .map_err(|err| invalid(&tool, err.to_string()))?;

    let project = optional_string(object, "project", &tool)?;
    if let Some(why) = project
        .as_deref()
        .and_then(|project| project_problem(scope, project))
    {
        return Err(invalid(&tool, why));
    }

    Ok(ParsedInput {
        request: SaveMemoryRequest {
            action,
            scope,
            memory_type,
            title: optional_string(object, "title", &tool)?,
            description: optional_string(object, "description", &tool)?,
            content: optional_string(object, "content", &tool)?,
            source,
            reason: optional_string(object, "reason", &tool)?,
            dedupe_key: optional_string(object, "dedupe_key", &tool)?,
            target_file: optional_string(object, "target_file", &tool)?,
        },
        project,
    })
}

fn required_string(object: &Map<String, Value>, field: &str, tool: &ToolId) -> ToolResult<String> {
    object
        .get(field)
        .and_then(Value::as_str)
        .map(ToOwned::to_owned)
        .ok_or_else(|| invalid(tool, format!("SaveMemory input requires string `{field}`")))
}

fn optional_string(
    object: &Map<String, Value>,
    field: &str,
    tool: &ToolId,
) -> ToolResult<Option<String>> {
    match object.get(field) {
        Some(Value::String(raw)) => {
            if raw.trim().is_empty() {
                Ok(None)
            } else {
                Ok(Some(raw.clone()))
            }
        }
        Some(Value::Null) | None => Ok(None),
        Some(_) => Err(invalid(
            tool,
            format!("`{field}` must be a string when provided"),
        )),
    }
}

fn invalid(tool: &ToolId, reason: String) -> ToolError {
    ToolError::InvalidInput {
        tool: tool.clone(),
        reason,
        error_code: Some(INVALID_INPUT_CODE),
    }
}

fn scope_as_str(scope: rebon_session::memory_paths::MemoryScope) -> &'static str {
    match scope {
        rebon_session::memory_paths::MemoryScope::User => "user",
        rebon_session::memory_paths::MemoryScope::Repo => "repo",
    }
}

/// Provider-visible description under the lean prompt profile.
const LEAN_DESCRIPTION: &str =
    "Save (`upsert`) or `delete` a durable memory. Call it on your own the moment you learn \
something lasting, before you go on: scope `user` for what holds in every project (who the user is, how they want \
you to work), scope `repo` for this project's rules, conventions, decisions and gotchas. Never \
for task progress or what the repository already records. \
For `upsert`: pass `type`, `title`, `description` (the one-line MEMORY.md hook), and `content`, \
and omit `target_file` (or pass null) when creating a new memory — the filename is generated \
automatically and a matching `title` updates in place. Only pass `target_file` (an existing `.md` \
basename from MEMORY.md, no path) to update or `delete` a specific existing file; `delete` needs \
`target_file` or `title`.";

fn lean_schema() -> ToolInputSchema {
    json!({
        "type": "object",
        "properties": {
            "action": {
                "type": "string",
                "enum": ["upsert", "delete"],
                "description": "`upsert` to create or update a memory, `delete` to remove one."
            },
            "scope": {
                "type": "string",
                "enum": ["user", "repo"],
                "description": "`user` (global across projects) or `repo` (this project, or `project`)."
            },
            "type": {
                "type": ["string", "null"],
                "enum": ["user", "feedback", "project", "reference"],
                "description": "Required for upsert; omit or pass null for delete."
            },
            "title": {
                "type": ["string", "null"],
                "description": "Required for upsert; optional for delete. Matching an existing title updates in place."
            },
            "description": {
                "type": ["string", "null"],
                "description": "Required for upsert. One-line summary shown in MEMORY.md."
            },
            "content": {
                "type": ["string", "null"],
                "description": "Required for upsert. Full durable memory body."
            },
            "target_file": {
                "type": ["string", "null"],
                "description": "Optional bare .md filename from MEMORY.md (no path, not MEMORY.md). Omit or pass null to create a new memory; pass an existing filename to update or delete it."
            },
            "project": {
                "type": ["string", "null"],
                "description": "Scope `repo` only: absolute path of another project this memory belongs to. Omit or pass null for the current project or scope `user`."
            }
        },
        "required": ["action", "scope"],
        "additionalProperties": false
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use rebon_tool::Tool;

    /// `std::env::set_var` is process-wide, so the tests that rewrite HOME
    /// take this before touching it — and it is *the* lock this crate's
    /// tests take, not a second one.
    ///
    /// This module kept its own until the store moved in beside it.
    /// Two locks over one process-global serialise nothing:
    /// `loaded_files` started reading the real `~/.rebon/REBON.md` whenever
    /// one of these tests happened to restore the environment mid-read. A
    /// lock cannot be shared across *crates* and does not need to be, since
    /// each test binary is its own process; inside one crate there is one.
    use crate::memory::test_env::env_test_lock;

    struct EnvGuard {
        _env_lock: std::sync::MutexGuard<'static, ()>,
        _temp: tempfile::TempDir,
        prev_home: Option<std::ffi::OsString>,
        prev_userprofile: Option<std::ffi::OsString>,
        prev_rebon_config_dir: Option<std::ffi::OsString>,
    }

    impl EnvGuard {
        fn new() -> Self {
            let env_lock = env_test_lock()
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let temp = tempfile::tempdir().expect("temp home");
            let prev_home = std::env::var_os("HOME");
            let prev_userprofile = std::env::var_os("USERPROFILE");
            let prev_rebon_config_dir = std::env::var_os("REBON_CONFIG_DIR");
            std::env::set_var("HOME", temp.path());
            std::env::set_var("USERPROFILE", temp.path());
            std::env::set_var("REBON_CONFIG_DIR", temp.path().join(".rebon-test"));
            Self {
                _env_lock: env_lock,
                _temp: temp,
                prev_home,
                prev_userprofile,
                prev_rebon_config_dir,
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

    #[test]
    fn schema_exposes_scope_and_type_taxonomy() {
        let schema = SaveMemoryTool.input_schema();
        assert_eq!(
            schema["properties"]["scope"]["enum"],
            json!(["user", "repo"])
        );
        assert_eq!(
            schema["properties"]["type"]["enum"],
            json!(["user", "feedback", "project", "reference"])
        );
    }

    #[tokio::test]
    async fn validates_project_as_invalid_storage_scope() {
        let tool = SaveMemoryTool;
        let outcome = tool
            .validate_input(
                &json!({"action":"upsert","scope":"project"}),
                &ToolContext::new(),
            )
            .await
            .unwrap();
        assert!(!outcome.is_valid());
        assert!(outcome
            .message
            .unwrap()
            .contains("storage scope must be `user` or `repo`"));
    }

    #[tokio::test]
    async fn call_writes_memory_with_cwd() {
        let _env = EnvGuard::new();
        let tool = SaveMemoryTool;
        let context = ToolContext::new().with_cwd("/repo");
        let output = tool
            .call(
                json!({
                    "action": "upsert",
                    "scope": "user",
                    "type": "feedback",
                    "title": "Prefer terse replies",
                    "description": "User prefers concise final responses",
                    "content": "The user prefers concise final responses without repeated summaries."
                }),
                &context,
            )
            .await
            .unwrap();
        assert_eq!(output["status"], "created");
        assert!(output["memory_path"]
            .as_str()
            .unwrap()
            .ends_with("feedback-prefer-terse-replies.md"));
        assert!(output["memoryNotification"]
            .as_str()
            .unwrap()
            .contains("Memory updated"));
    }

    fn project_memory(project: &str) -> Value {
        json!({
            "action": "upsert",
            "scope": "repo",
            "type": "project",
            "title": "Verify with cargo test",
            "description": "The acceptance check runs cargo test -p calc",
            "content": "Run `cargo test -p calc` before calling a change done.",
            "project": project,
        })
    }

    #[tokio::test]
    async fn a_named_project_gets_the_repo_memory_instead_of_the_sessions_own() {
        let _env = EnvGuard::new();
        let project = tempfile::tempdir().expect("project dir");
        let project_path = project.path().to_string_lossy().into_owned();
        let session = tempfile::tempdir().expect("router workspace");
        let context = ToolContext::new().with_cwd(session.path().to_string_lossy().into_owned());

        let output = SaveMemoryTool
            .call(project_memory(&project_path), &context)
            .await
            .unwrap();

        let written = std::path::PathBuf::from(output["memory_path"].as_str().unwrap());
        let project_dir =
            rebon_session::memory_paths::repo_memory_dir(&project_path).expect("project memory");
        let session_dir =
            rebon_session::memory_paths::repo_memory_dir(&session.path().to_string_lossy())
                .expect("session memory");
        assert!(written.starts_with(&project_dir), "{written:?}");
        assert!(
            !session_dir.exists(),
            "nothing lands in the session's own memory"
        );
        let index = std::fs::read_to_string(project_dir.join("MEMORY.md")).unwrap();
        assert!(index.contains("cargo test -p calc"));
    }

    #[tokio::test]
    async fn a_project_needs_repo_scope_an_absolute_path_and_a_directory() {
        let _env = EnvGuard::new();
        let context = ToolContext::new().with_cwd("/repo");

        let mut user_scoped = project_memory("/somewhere");
        user_scoped["scope"] = json!("user");
        let outcome = SaveMemoryTool
            .validate_input(&user_scoped, &context)
            .await
            .unwrap();
        assert!(!outcome.is_valid());
        assert!(outcome.message.unwrap().contains("only with scope `repo`"));

        let outcome = SaveMemoryTool
            .validate_input(&project_memory("relative/dir"), &context)
            .await
            .unwrap();
        assert!(!outcome.is_valid());
        assert!(outcome.message.unwrap().contains("absolute path"));

        let missing = tempfile::tempdir().expect("temp").path().join("gone");
        let error = SaveMemoryTool
            .call(project_memory(&missing.to_string_lossy()), &context)
            .await
            .unwrap_err();
        assert!(error.to_string().contains("not a directory"), "{error}");
    }

    #[test]
    fn the_schema_offers_a_project_for_repo_memory() {
        let schema = SaveMemoryTool.input_schema();
        // Nullable, like `ReadMemory`'s: a provider that requires every
        // declared property can be answered with null for scope `user`.
        assert_eq!(
            schema["properties"]["project"]["type"],
            json!(["string", "null"])
        );
        assert_eq!(
            schema["properties"]["target_file"]["type"],
            json!(["string", "null"])
        );
        assert_eq!(schema["required"], json!(["action", "scope"]));

        let lean = lean_schema();
        for field in [
            "type",
            "title",
            "description",
            "content",
            "target_file",
            "project",
        ] {
            assert_eq!(
                lean["properties"][field]["type"],
                json!(["string", "null"]),
                "lean_schema.{field} should be nullable for strict-schema providers"
            );
        }
    }

    #[tokio::test]
    async fn strict_schema_null_and_empty_optional_fields_succeed() {
        use rebon_tool::validation::validate_schema;

        let _env = EnvGuard::new();
        let context = ToolContext::new().with_cwd("/repo");
        let mut strict = lean_schema();
        strict["required"] = json!([
            "action",
            "scope",
            "type",
            "title",
            "description",
            "content",
            "target_file",
            "project"
        ]);
        let call = json!({
            "action": "upsert",
            "scope": "user",
            "type": "feedback",
            "title": "Strict Schema Save",
            "description": "Works under strict schema",
            "content": "Nullable fields accept null.",
            "target_file": null,
            "project": null
        });
        validate_schema(SAVE_MEMORY_TOOL_NAME, &strict, &call).unwrap();
        let saved = SaveMemoryTool.call(call, &context).await.unwrap();
        assert_eq!(saved["status"], "created");

        let empty_strings = json!({
            "action": "upsert",
            "scope": "user",
            "type": "feedback",
            "title": "Empty Optional Strings",
            "description": "Empty optional fields are treated as omitted",
            "content": "Still works.",
            "target_file": "",
            "project": ""
        });
        let saved = SaveMemoryTool.call(empty_strings, &context).await.unwrap();
        assert_eq!(saved["status"], "created");
    }

    /// User memory is keyed by the config home, so a session with no cwd can
    /// still save and delete it — and it must not land in any project bucket.
    #[tokio::test]
    async fn user_scope_needs_no_cwd_and_stays_out_of_every_project() {
        let _env = EnvGuard::new();
        let context = ToolContext::new();
        let saved = SaveMemoryTool
            .call(
                json!({
                    "action": "upsert",
                    "scope": "user",
                    "type": "feedback",
                    "title": "Prefer terse replies",
                    "description": "The person wants the short version",
                    "content": "Answer briefly.",
                }),
                &context,
            )
            .await
            .unwrap();
        assert_eq!(saved["scope"], "user");
        let path = std::path::PathBuf::from(saved["memory_path"].as_str().unwrap());
        let user_dir = rebon_session::memory_paths::user_memory_dir().expect("user memory dir");
        assert!(path.starts_with(&user_dir), "{path:?} escaped user memory");
        assert!(
            !path.to_string_lossy().contains("projects"),
            "user memory must not be keyed by a project: {path:?}"
        );
        let note = saved["memoryNotification"].as_str().unwrap();
        assert!(note.starts_with("Memory updated in "), "{note}");
        assert!(
            !note.contains("./"),
            "a no-cwd save has no cwd form to show: {note}"
        );

        let deleted = SaveMemoryTool
            .call(
                json!({
                    "action": "delete",
                    "scope": "user",
                    "target_file": path.file_name().unwrap().to_string_lossy(),
                }),
                &context,
            )
            .await
            .unwrap();
        assert_eq!(deleted["status"], "deleted");
        assert!(!path.exists());
    }

    /// Repo memory without a project directory has nothing to key itself by,
    /// and says so instead of falling back to the process's directory.
    #[tokio::test]
    async fn repo_scope_without_a_directory_is_refused_not_guessed() {
        let _env = EnvGuard::new();
        let context = ToolContext::new();
        let error = SaveMemoryTool
            .call(
                json!({
                    "action": "upsert",
                    "scope": "repo",
                    "type": "project",
                    "title": "Where does this go",
                    "description": "Nothing to key it by",
                    "content": "Body.",
                }),
                &context,
            )
            .await
            .unwrap_err();
        assert!(error.to_string().contains("cwd_missing"), "{error}");
        assert!(error.to_string().contains("pass `project`"), "{error}");

        let project = tempfile::tempdir().expect("project dir");
        let saved = SaveMemoryTool
            .call(
                json!({
                    "action": "upsert",
                    "scope": "repo",
                    "type": "project",
                    "title": "Where does this go",
                    "description": "Keyed by the project",
                    "content": "Body.",
                    "project": project.path().to_string_lossy(),
                }),
                &context,
            )
            .await
            .unwrap();
        let path = std::path::PathBuf::from(saved["memory_path"].as_str().unwrap());
        let project_dir =
            rebon_session::memory_paths::repo_memory_dir(&project.path().to_string_lossy())
                .unwrap();
        assert!(path.starts_with(&project_dir), "{path:?}");
    }
}

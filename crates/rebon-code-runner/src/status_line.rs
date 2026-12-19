//! Contained status-line script execution backed by the unified `rebon-verve`
//! runtime (Verve / Boa 0.22).
//!
//! Runs a synchronous `export default` or `export function render` status-line
//! module inside a one-shot hardened `rebon-verve` child with OS containment,
//! frozen payload, captured `console.log`, and strict wall-clock/cancel bounds.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use futures_util::future::BoxFuture;
use serde_json::Value;
use thiserror::Error;

use crate::{run_code_program_with_runtime, CodeProgramError, CodeRuntime, CodeToolDispatcher};

pub const STATUS_LINE_SCRIPT_SOURCE_BYTES: usize = 28 * 1024;
pub const STATUS_LINE_SCRIPT_PAYLOAD_BYTES: usize = 32 * 1024;
pub const STATUS_LINE_SCRIPT_MAX_LINES: usize = 5;
pub const STATUS_LINE_SCRIPT_TIMEOUT: Duration = Duration::from_millis(1_200);

#[derive(Debug, Error)]
pub enum StatusLineScriptError {
    #[error("failed to locate or harden the bundled verve runner: {0}")]
    RuntimeUnavailable(String),
    #[error("failed to read status script `{path}`: {source}")]
    ScriptIo { path: PathBuf, source: io::Error },
    #[error("status script exceeds the {limit}-byte source limit")]
    SourceTooLarge { limit: usize },
    #[error("status script payload exceeds the {limit}-byte limit")]
    PayloadTooLarge { limit: usize },
    #[error("invalid status script module: {0}")]
    InvalidModule(&'static str),
    #[error("status script timed out")]
    Timeout,
    #[error("status script cancelled")]
    Cancelled,
    #[error("status script returned an empty result")]
    Empty,
    #[error("status script returned a non-string result")]
    NonStringResult,
    #[error("status script failed: {0}")]
    Script(String),
}

#[derive(Debug, Clone)]
pub struct StatusLineScriptOutput {
    pub lines: Vec<String>,
    pub logs: Vec<String>,
    pub elapsed: Duration,
}

struct NoopToolDispatcher;

impl CodeToolDispatcher for NoopToolDispatcher {
    fn dispatch(
        &self,
        name: String,
        _input: Value,
    ) -> BoxFuture<'static, Result<Value, String>> {
        Box::pin(async move { Err(format!("status script cannot invoke tool `{name}`")) })
    }
}

fn cached_runtime() -> Result<CodeRuntime, StatusLineScriptError> {
    static RUNTIME: OnceLock<Result<CodeRuntime, String>> = OnceLock::new();
    RUNTIME
        .get_or_init(|| CodeRuntime::discover().map_err(|err| err.message))
        .clone()
        .map_err(StatusLineScriptError::RuntimeUnavailable)
}

pub async fn run_status_line_script_file(
    script: &Path,
    payload: Value,
    working_directory: &Path,
    columns: u16,
    lines: u16,
    cancelled: Option<Arc<AtomicBool>>,
) -> Result<StatusLineScriptOutput, StatusLineScriptError> {
    let working_directory =
        absolute_path(working_directory).map_err(|source| StatusLineScriptError::ScriptIo {
            path: working_directory.to_path_buf(),
            source,
        })?;
    let script = if script.is_absolute() {
        script.to_path_buf()
    } else {
        working_directory.join(script)
    };
    let raw = fs::read(&script).map_err(|source| StatusLineScriptError::ScriptIo {
        path: script.clone(),
        source,
    })?;
    if raw.len() > STATUS_LINE_SCRIPT_SOURCE_BYTES {
        return Err(StatusLineScriptError::SourceTooLarge {
            limit: STATUS_LINE_SCRIPT_SOURCE_BYTES,
        });
    }
    let source =
        std::str::from_utf8(&raw).map_err(|error| StatusLineScriptError::ScriptIo {
            path: script,
            source: io::Error::new(io::ErrorKind::InvalidData, error),
        })?;
    let runtime = cached_runtime()?;
    run_status_line_script_source_with_runtime(
        source,
        payload,
        columns,
        lines,
        STATUS_LINE_SCRIPT_TIMEOUT,
        cancelled,
        runtime,
    )
    .await
}

pub async fn run_status_line_script_source_with_runtime(
    source: &str,
    mut payload: Value,
    columns: u16,
    lines: u16,
    timeout: Duration,
    cancelled: Option<Arc<AtomicBool>>,
    runtime: CodeRuntime,
) -> Result<StatusLineScriptOutput, StatusLineScriptError> {
    if source.len() > STATUS_LINE_SCRIPT_SOURCE_BYTES {
        return Err(StatusLineScriptError::SourceTooLarge {
            limit: STATUS_LINE_SCRIPT_SOURCE_BYTES,
        });
    }
    if let Some(cancel) = cancelled.as_ref() {
        if cancel.load(Ordering::Acquire) {
            return Err(StatusLineScriptError::Cancelled);
        }
    }
    if let Some(object) = payload.as_object_mut() {
        object.insert(
            "terminal".into(),
            serde_json::json!({ "columns": columns, "lines": lines }),
        );
    }
    let payload_json = serde_json::to_string(&payload)
        .map_err(|err| StatusLineScriptError::Script(format!("serialize payload: {err}")))?;
    if payload_json.len() > STATUS_LINE_SCRIPT_PAYLOAD_BYTES {
        return Err(StatusLineScriptError::PayloadTooLarge {
            limit: STATUS_LINE_SCRIPT_PAYLOAD_BYTES,
        });
    }
    let wrapped = wrap_status_line_module(source, &payload_json)?;
    let started = Instant::now();
    let dispatcher: Arc<dyn CodeToolDispatcher> = Arc::new(NoopToolDispatcher);
    let run_fut = run_code_program_with_runtime(wrapped, dispatcher, timeout, runtime);

    let outcome = match cancelled {
        Some(flag) => {
            tokio::select! {
                biased;
                _ = wait_cancelled(flag) => return Err(StatusLineScriptError::Cancelled),
                res = run_fut => res.map_err(map_program_error)?,
            }
        }
        None => run_fut.await.map_err(map_program_error)?,
    };

    let text = outcome
        .result
        .as_ref()
        .and_then(Value::as_str)
        .ok_or(StatusLineScriptError::NonStringResult)?;
    let text = text.trim_end_matches(['\r', '\n']);
    if text.trim().is_empty() {
        return Err(StatusLineScriptError::Empty);
    }
    Ok(StatusLineScriptOutput {
        lines: text
            .lines()
            .take(STATUS_LINE_SCRIPT_MAX_LINES)
            .map(str::to_string)
            .collect(),
        logs: outcome.logs,
        elapsed: started.elapsed(),
    })
}

async fn wait_cancelled(flag: Arc<AtomicBool>) {
    while !flag.load(Ordering::Acquire) {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

fn map_program_error(err: CodeProgramError) -> StatusLineScriptError {
    if err.message.to_ascii_lowercase().contains("timed out") {
        StatusLineScriptError::Timeout
    } else if err.message.to_ascii_lowercase().contains("cancelled") {
        StatusLineScriptError::Cancelled
    } else {
        StatusLineScriptError::Script(err.message)
    }
}

fn absolute_path(path: &Path) -> io::Result<PathBuf> {
    if path.is_absolute() {
        Ok(path.to_path_buf())
    } else {
        std::env::current_dir().map(|current| current.join(path))
    }
}

fn wrap_status_line_module(
    source: &str,
    payload_json: &str,
) -> Result<String, StatusLineScriptError> {
    const DEFAULT_EXPORT: &str = "export default";
    const NAMED_EXPORT: &str = "export function render";
    const BINDING: &str = "__rebon_status_render_7d5b";

    let source = source.strip_prefix('\u{feff}').unwrap_or(source);
    let transformed = if let Some(index) = source.rfind(DEFAULT_EXPORT) {
        let mut transformed = String::with_capacity(source.len() + 256);
        transformed.push_str(&source[..index]);
        transformed.push_str("const ");
        transformed.push_str(BINDING);
        transformed.push_str(" =");
        transformed.push_str(&source[index + DEFAULT_EXPORT.len()..]);
        transformed
    } else if let Some(index) = source.rfind(NAMED_EXPORT) {
        let mut transformed = String::with_capacity(source.len() + 256);
        transformed.push_str(&source[..index]);
        transformed.push_str("function ");
        transformed.push_str(BINDING);
        transformed.push_str(&source[index + NAMED_EXPORT.len()..]);
        transformed
    } else {
        return Err(StatusLineScriptError::InvalidModule(
            "expected a synchronous `export default` or `export function render`",
        ));
    };

    let escaped_payload = serde_json::to_string(payload_json)
        .map_err(|err| StatusLineScriptError::Script(err.to_string()))?;

    Ok(format!(
        r#"const __rebon_freeze_7d5b = (v) => {{
  if (v && typeof v === 'object') {{
    Object.freeze(v);
    for (const k of Object.keys(v)) __rebon_freeze_7d5b(v[k]);
  }}
  return v;
}};
const payload = __rebon_freeze_7d5b(JSON.parse({escaped_payload}));
{transformed}
if (typeof {BINDING} !== 'function') {{
  throw new TypeError('status script export must be a function');
}}
const __rebon_status_value_7d5b = {BINDING}(payload);
if (__rebon_status_value_7d5b && (typeof __rebon_status_value_7d5b === 'object' || typeof __rebon_status_value_7d5b === 'function') && typeof __rebon_status_value_7d5b.then === 'function') {{
  throw new TypeError('status script export must be synchronous');
}}
return __rebon_status_value_7d5b;"#
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wrap_rejects_module_without_supported_export() {
        let err = wrap_status_line_module("const x = 1;", "{}").unwrap_err();
        assert!(matches!(err, StatusLineScriptError::InvalidModule(_)));
    }

    #[tokio::test]
    async fn status_line_script_renders_frozen_payload_and_caps_lines() {
        let runtime = match CodeRuntime::discover() {
            Ok(rt) => rt,
            Err(_) => return,
        };
        let source = r#"
export default function(ctx) {
  console.log("hi");
  return `${ctx.model}:${ctx.terminal.columns}x${ctx.terminal.lines}\n2\n3\n4\n5\n6`;
}
"#;
        let out = run_status_line_script_source_with_runtime(
            source,
            serde_json::json!({ "model": "sonnet" }),
            120,
            40,
            Duration::from_secs(5),
            None,
            runtime,
        )
        .await
        .unwrap();
        assert_eq!(out.lines, vec!["sonnet:120x40", "2", "3", "4", "5"]);
        assert_eq!(out.logs, vec!["hi"]);
    }

    #[tokio::test]
    async fn status_line_script_rejects_async_return() {
        let runtime = match CodeRuntime::discover() {
            Ok(rt) => rt,
            Err(_) => return,
        };
        let err = run_status_line_script_source_with_runtime(
            "export default async function() { return 'nope'; }",
            serde_json::json!({}),
            80,
            24,
            Duration::from_secs(5),
            None,
            runtime,
        )
        .await
        .unwrap_err();
        assert!(matches!(err, StatusLineScriptError::Script(_)));
    }
}

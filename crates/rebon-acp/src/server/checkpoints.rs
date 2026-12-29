use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use rebon_proto::types::{
    AcpCheckpointEntry, AcpCheckpointFileHistory, AcpRewindScope, JsonRpcError,
    SessionCheckpointsResult, SessionForkParams, SessionForkResult, SessionRewindParams,
    SessionRewindResult,
};

static FORK_SEQ: AtomicU64 = AtomicU64::new(1);

fn mint_fork_session_id() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let seq = FORK_SEQ.fetch_add(1, Ordering::Relaxed);
    format!("fork-{nanos:x}-{seq}")
}

fn encode_hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}

fn decode_sha256_hex(hex: &str) -> Option<[u8; 32]> {
    let trimmed = hex.trim();
    if trimmed.len() != 64 {
        return None;
    }
    let mut out = [0u8; 32];
    for (index, slot) in out.iter_mut().enumerate() {
        let pair = trimmed.get(index * 2..index * 2 + 2)?;
        *slot = u8::from_str_radix(pair, 16).ok()?;
    }
    Some(out)
}

/// Collect a session's ACP checkpoints and file-snapshot restore capability
/// from its ACP/Rebon transcript & file-history store.
pub fn collect_session_checkpoints(
    projects_root: &Path,
    cwd: &str,
    session_id: &str,
) -> Result<SessionCheckpointsResult, JsonRpcError> {
    let path = rebon_session::transcript_file_path(projects_root, cwd, session_id);
    if !path.is_file() {
        return Ok(SessionCheckpointsResult {
            session_id: session_id.to_string(),
            cwd: cwd.to_string(),
            source_head_uuid: None,
            transcript_sha256: None,
            rewind_supported: false,
            fork_supported: false,
            checkpoints: Vec::new(),
        });
    }
    let canonical = rebon_session::load_session_history(&path)
        .map_err(|error| JsonRpcError::internal_error(error.to_string()))?;
    let store = rebon_session::FileHistoryStore::new(projects_root, cwd, session_id);
    let total = canonical.turns.len();
    let checkpoints = canonical
        .turns
        .iter()
        .enumerate()
        .map(|(index, turn)| {
            let capability = store.restore_capability(&turn.user_uuid);
            let (file_history, transcript_edit_evidence) = match capability {
                rebon_session::FileRestoreCapability::Clean(plan) => {
                    let stats = store.diff_stats(&turn.user_uuid).ok().flatten();
                    (
                        AcpCheckpointFileHistory::Retained {
                            files: plan.writes + plan.deletes,
                            writes: plan.writes,
                            deletes: plan.deletes,
                            unchanged: plan.unchanged,
                            insertions: stats.as_ref().map_or(0, |stats| stats.insertions),
                            deletions: stats.as_ref().map_or(0, |stats| stats.deletions),
                        },
                        Vec::new(),
                    )
                }
                rebon_session::FileRestoreCapability::Conflicted(plan) => {
                    let paths = plan
                        .paths
                        .iter()
                        .filter(|path| path.conflict_reason.is_some())
                        .map(|path| path.display_path.clone())
                        .collect::<Vec<_>>();
                    (
                        AcpCheckpointFileHistory::Conflicted {
                            conflicts: plan.conflicts,
                            paths: paths.clone(),
                            reason: "current files differ from their recorded post-turn bytes"
                                .into(),
                        },
                        paths,
                    )
                }
                rebon_session::FileRestoreCapability::Unavailable(reason) => (
                    AcpCheckpointFileHistory::Unavailable {
                        reason: match reason {
                            rebon_session::FileRestoreUnavailableReason::MissingManifest => {
                                "No retained code snapshot exists for this session.".into()
                            }
                            rebon_session::FileRestoreUnavailableReason::CorruptManifest(_) => {
                                "Retained code history is corrupt; inspect or remove the file-history manifest before retrying."
                                    .into()
                            }
                            rebon_session::FileRestoreUnavailableReason::MissingSnapshot => {
                                "No code snapshot was retained for this checkpoint.".into()
                            }
                            rebon_session::FileRestoreUnavailableReason::MissingOrCorruptBackup(_) => {
                                "A retained code backup is missing or corrupt; restore it from backup before retrying."
                                    .into()
                            }
                            rebon_session::FileRestoreUnavailableReason::UnknownExpectedCurrent(_) => {
                                "The current file revision cannot be verified safely, so code rewind is disabled."
                                    .into()
                            }
                        },
                    },
                    Vec::new(),
                ),
            };
            AcpCheckpointEntry {
                turn_number: turn.turn_number,
                user_uuid: turn.user_uuid.clone(),
                parent_uuid: turn.parent_uuid.clone(),
                prompt: turn.prompt.clone(),
                timestamp: turn.timestamp.clone(),
                timestamp_ms: None,
                later_turn_count: total.saturating_sub(index),
                is_current: index + 1 == total,
                file_history,
                transcript_edit_evidence,
            }
        })
        .collect();

    Ok(SessionCheckpointsResult {
        session_id: session_id.to_string(),
        cwd: cwd.to_string(),
        source_head_uuid: Some(canonical.source_head_uuid),
        transcript_sha256: Some(encode_hex(&canonical.stamp.sha256)),
        rewind_supported: true,
        fork_supported: true,
        checkpoints,
    })
}

/// Execute an ACP `_session/rewind` request against a session's transcript and
/// file-history snapshots.
pub fn execute_session_rewind(
    projects_root: &Path,
    cwd: &str,
    params: &SessionRewindParams,
) -> Result<SessionRewindResult, JsonRpcError> {
    let path = rebon_session::transcript_file_path(projects_root, cwd, &params.session_id);
    let canonical = rebon_session::load_session_history(&path)
        .map_err(|error| JsonRpcError::invalid_params(error.to_string()))?;

    let matched_turn = canonical
        .turns
        .iter()
        .find(|turn| turn.user_uuid == params.checkpoint_id);

    let expected_sha256 = match params.expected_sha256.as_deref() {
        Some(hex) => decode_sha256_hex(hex).ok_or_else(|| {
            JsonRpcError::invalid_params("_session/rewind expectedSha256 must be 64 hex characters")
        })?,
        None => canonical.stamp.sha256,
    };
    let expected_source_head_uuid = params
        .expected_source_head_uuid
        .clone()
        .unwrap_or_else(|| canonical.source_head_uuid.clone());
    let boundary_parent_uuid = params
        .boundary_parent_uuid
        .clone()
        .or_else(|| matched_turn.and_then(|turn| turn.parent_uuid.clone()));
    let selected_prompt = params
        .selected_prompt
        .clone()
        .or_else(|| matched_turn.map(|turn| turn.prompt.clone()))
        .unwrap_or_default();
    let mutation_id = params
        .mutation_id
        .clone()
        .unwrap_or_else(|| format!("acp-rewind-{}", params.checkpoint_id));

    let request = rebon_session::RewindConversationRequest {
        mutation_id,
        session_id: params.session_id.clone(),
        cwd: cwd.to_string(),
        selected_user_uuid: params.checkpoint_id.clone(),
        boundary_parent_uuid,
        selected_prompt,
        expected_sha256,
        expected_source_head_uuid,
    };

    let code_store = rebon_session::FileHistoryStore::new(projects_root, cwd, &params.session_id);
    match params.scope {
        AcpRewindScope::Conversation => {
            let receipt = rebon_session::rewind_conversation(projects_root, &path, &request)
                .map_err(|error| JsonRpcError::internal_error(error.to_string()))?;
            let prefill_prompt = (receipt.old_stamp.sha256 != receipt.new_stamp.sha256)
                .then_some(receipt.prefill_prompt);
            Ok(SessionRewindResult {
                summary: "Conversation rewind committed; code was not requested.".to_string(),
                prefill_prompt,
                recovery_backup: Some(receipt.recovery_backup.display().to_string()),
                conflicts: Vec::new(),
                errors: Vec::new(),
            })
        }
        AcpRewindScope::Code => {
            let lock = rebon_session::try_acquire_session_active_lock(
                projects_root,
                cwd,
                &params.session_id,
            )
            .map_err(|error| JsonRpcError::internal_error(error.to_string()))?
            .ok_or_else(|| {
                JsonRpcError::internal_error("session is busy; code was unchanged")
            })?;
            let report = code_store
                .apply_snapshot(&request.selected_user_uuid, &lock)
                .map_err(|error| JsonRpcError::internal_error(error.to_string()))?;
            let conflicts = report.conflicts.clone();
            let errors = report.errors.clone();
            Ok(SessionRewindResult {
                summary: format!(
                    "Code-only restore changed {} file(s), skipped {} ({} late conflict(s), {} error(s)); conversation was unchanged.",
                    report.restored,
                    report.skipped,
                    conflicts.len(),
                    errors.len()
                ),
                prefill_prompt: None,
                recovery_backup: None,
                conflicts,
                errors,
            })
        }
        AcpRewindScope::Both => {
            if !matches!(
                code_store.restore_capability(&request.selected_user_uuid),
                rebon_session::FileRestoreCapability::Clean(_)
            ) {
                return Err(JsonRpcError::invalid_params(
                    "combined rewind refused before mutation because code preflight is unavailable or conflicted",
                ));
            }
            let lock = rebon_session::try_acquire_session_active_lock(
                projects_root,
                cwd,
                &params.session_id,
            )
            .map_err(|error| JsonRpcError::internal_error(error.to_string()))?
            .ok_or_else(|| {
                JsonRpcError::internal_error("session is busy; conversation and code were unchanged")
            })?;
            let receipt = rebon_session::rewind_conversation_locked(
                projects_root,
                &path,
                &request,
                &lock,
            )
            .map_err(|error| JsonRpcError::internal_error(error.to_string()))?;
            let prefill_prompt = (receipt.old_stamp.sha256 != receipt.new_stamp.sha256)
                .then_some(receipt.prefill_prompt);
            let recovery_backup = Some(receipt.recovery_backup.display().to_string());
            match code_store.apply_snapshot(&request.selected_user_uuid, &lock) {
                Ok(report) => {
                    let conflicts = report.conflicts.clone();
                    let errors = report.errors.clone();
                    Ok(SessionRewindResult {
                        summary: format!(
                            "Conversation committed, then code changed {} file(s) and skipped {} ({} conflict(s), {} error(s)). Sequential result; not atomic.",
                            report.restored,
                            report.skipped,
                            conflicts.len(),
                            errors.len()
                        ),
                        prefill_prompt,
                        recovery_backup,
                        conflicts,
                        errors,
                    })
                }
                Err(error) => Ok(SessionRewindResult {
                    summary: format!(
                        "Partial non-atomic result: conversation committed, but code did not complete: {error}"
                    ),
                    prefill_prompt,
                    recovery_backup,
                    conflicts: Vec::new(),
                    errors: vec![error.to_string()],
                }),
            }
        }
    }
}

/// Execute an ACP `_session/fork` request: copy the canonical transcript chain
/// from the start through the end of the selected checkpoint's turn (including
/// its assistant reply and tool exchanges) into a brand-new session without
/// mutating the source session.
pub fn execute_session_fork(
    projects_root: &Path,
    cwd: &str,
    params: &SessionForkParams,
) -> Result<SessionForkResult, JsonRpcError> {
    let source_path = rebon_session::transcript_file_path(projects_root, cwd, &params.session_id);
    if !source_path.is_file() {
        return Err(JsonRpcError::invalid_params(format!(
            "source session transcript not found for {}",
            params.session_id
        )));
    }
    let canonical = rebon_session::load_session_history(&source_path)
        .map_err(|error| JsonRpcError::internal_error(error.to_string()))?;
    let Some(turn_index) = canonical
        .turns
        .iter()
        .position(|turn| turn.user_uuid == params.checkpoint_id)
    else {
        return Err(JsonRpcError::invalid_params(format!(
            "checkpoint {} not found in session {}",
            params.checkpoint_id, params.session_id
        )));
    };

    let loaded = rebon_session::load_transcript_from_file(&source_path)
        .map_err(|error| JsonRpcError::internal_error(error.to_string()))?
        .ok_or_else(|| JsonRpcError::invalid_params("source session has no transcript entries"))?;

    let end_index = match canonical.turns.get(turn_index + 1) {
        Some(next_turn) => loaded
            .messages
            .iter()
            .position(|entry| entry.uuid == next_turn.user_uuid)
            .unwrap_or(loaded.messages.len()),
        None => loaded.messages.len(),
    };
    let slice = &loaded.messages[..end_index];
    if slice.is_empty() {
        return Err(JsonRpcError::invalid_params(
            "selected checkpoint contains no messages to fork",
        ));
    }

    let new_session_id = params
        .new_session_id
        .as_deref()
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .map(str::to_string)
        .unwrap_or_else(mint_fork_session_id);
    if new_session_id == params.session_id {
        return Err(JsonRpcError::invalid_params(
            "_session/fork newSessionId must differ from source sessionId",
        ));
    }

    let target_path =
        rebon_session::ensure_session_file_path(projects_root, cwd, &new_session_id)
            .map_err(|error| JsonRpcError::internal_error(error.to_string()))?;
    if target_path.exists() {
        return Err(JsonRpcError::invalid_params(format!(
            "fork target session already exists: {new_session_id}"
        )));
    }

    let mut jsonl = Vec::new();
    for entry in slice {
        let mut raw = entry.raw.clone();
        if let Some(obj) = raw.as_object_mut() {
            if obj.contains_key("sessionId") {
                obj.insert(
                    "sessionId".to_string(),
                    serde_json::Value::String(new_session_id.clone()),
                );
            }
        }
        serde_json::to_writer(&mut jsonl, &raw)
            .map_err(|error| JsonRpcError::internal_error(error.to_string()))?;
        jsonl.push(b'\n');
    }
    rebon_session::write_file_atomically(&target_path, &jsonl)
        .map_err(|error| JsonRpcError::internal_error(error.to_string()))?;

    let derived_title = params
        .title
        .as_deref()
        .map(str::trim)
        .filter(|title| !title.is_empty())
        .map(str::to_string)
        .or_else(|| {
            rebon_session::load_session_title(projects_root, cwd, &params.session_id)
                .filter(|title| !title.trim().is_empty())
                .map(|title| format!("{title} · fork"))
        });
    if let Some(title) = derived_title.as_deref() {
        let _ = rebon_session::save_session_title(projects_root, cwd, &new_session_id, title);
    }
    if let Some(mode) = rebon_session::load_session_mode(projects_root, cwd, &params.session_id) {
        let _ = rebon_session::save_session_mode(projects_root, cwd, &new_session_id, &mode);
    }
    if let Some(agent) = rebon_session::load_session_agent(projects_root, cwd, &params.session_id) {
        let _ = rebon_session::save_session_agent(projects_root, cwd, &new_session_id, &agent);
    }
    let _ = rebon_session::record_session_created_at(projects_root, cwd, &new_session_id);

    Ok(SessionForkResult {
        session_id: new_session_id,
        cwd: cwd.to_string(),
        title: derived_title,
        copied_entries: slice.len(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::server::{DefaultHandler, RequestHandler};
    use serde_json::json;

    #[tokio::test]
    async fn acp_handler_advertises_and_serves_session_checkpoints() {
        let dir = tempfile::tempdir().unwrap();
        let cwd = dir.path().join("repo");
        std::fs::create_dir_all(&cwd).unwrap();
        let cwd_str = cwd.to_string_lossy().into_owned();
        let session_id = "acp-cp-test-1";

        let u1 = rebon_session::append_transcript_entry(
            dir.path(),
            &cwd_str,
            session_id,
            rebon_session::TranscriptWriteEntry::new(
                "user",
                json!({ "message": { "role": "user", "content": "first turn" } }),
            ),
        )
        .unwrap();
        let a1 = rebon_session::append_transcript_entry(
            dir.path(),
            &cwd_str,
            session_id,
            rebon_session::TranscriptWriteEntry::new(
                "assistant",
                json!({ "message": { "role": "assistant", "content": "first answer" } }),
            )
            .with_parent(u1.uuid.clone()),
        )
        .unwrap();
        let u2 = rebon_session::append_transcript_entry(
            dir.path(),
            &cwd_str,
            session_id,
            rebon_session::TranscriptWriteEntry::new(
                "user",
                json!({ "message": { "role": "user", "content": "second turn" } }),
            )
            .with_parent(a1.uuid.clone()),
        )
        .unwrap();
        rebon_session::append_transcript_entry(
            dir.path(),
            &cwd_str,
            session_id,
            rebon_session::TranscriptWriteEntry::new(
                "assistant",
                json!({ "message": { "role": "assistant", "content": "second answer" } }),
            )
            .with_parent(u2.uuid.clone()),
        )
        .unwrap();

        let mut handler = DefaultHandler::default();
        handler.projects_root = Some(dir.path().to_path_buf());
        let init = handler
            .handle_request(
                "initialize",
                Some(json!({ "protocolVersion": 1, "clientCapabilities": {} })),
            )
            .await
            .unwrap();
        assert_eq!(init["_meta"]["checkpoints"]["supported"], json!(true));
        assert_eq!(init["_meta"]["checkpoints"]["fork"], json!(true));

        let raw = handler
            .handle_request(
                "_session/checkpoints",
                Some(json!({ "sessionId": session_id, "cwd": cwd_str })),
            )
            .await
            .unwrap();
        let parsed: SessionCheckpointsResult = serde_json::from_value(raw).unwrap();
        assert_eq!(parsed.session_id, session_id);
        assert!(parsed.rewind_supported);
        assert!(parsed.fork_supported);
        assert_eq!(parsed.checkpoints.len(), 2);
        assert_eq!(parsed.checkpoints[0].user_uuid, u1.uuid);
        assert_eq!(parsed.checkpoints[0].prompt, "first turn");

        let fork_raw = handler
            .handle_request(
                "_session/fork",
                Some(json!({
                    "sessionId": session_id,
                    "cwd": cwd_str,
                    "checkpointId": u1.uuid,
                    "newSessionId": "acp-cp-fork-1",
                })),
            )
            .await
            .unwrap();
        let forked: SessionForkResult = serde_json::from_value(fork_raw).unwrap();
        assert_eq!(forked.session_id, "acp-cp-fork-1");
        assert_eq!(forked.copied_entries, 2);

        // Verify the forked session kept turn 1 + its full reply while source stays untouched.
        let forked_cp_raw = handler
            .handle_request(
                "_session/checkpoints",
                Some(json!({ "sessionId": "acp-cp-fork-1", "cwd": cwd_str })),
            )
            .await
            .unwrap();
        let forked_cp: SessionCheckpointsResult = serde_json::from_value(forked_cp_raw).unwrap();
        assert_eq!(forked_cp.checkpoints.len(), 1);
        assert_eq!(forked_cp.checkpoints[0].prompt, "first turn");

        let source_after_raw = handler
            .handle_request(
                "_session/checkpoints",
                Some(json!({ "sessionId": session_id, "cwd": cwd_str })),
            )
            .await
            .unwrap();
        let source_after: SessionCheckpointsResult =
            serde_json::from_value(source_after_raw).unwrap();
        assert_eq!(source_after.checkpoints.len(), 2);
    }
}

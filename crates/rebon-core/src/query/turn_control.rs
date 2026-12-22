use super::*;
use crate::turn_hook::{CacheTraceEvent, QueryEventSender, TurnHookContext};

/// Full-replay limit for transient failures before visible output.
pub(super) const MAX_TRANSIENT_REPLAYS: u32 = 8;
#[cfg(test)]
#[derive(Clone)]
struct TransientReplayBackoffProbe {
    entered: std::sync::Arc<tokio::sync::Notify>,
    delay: std::time::Duration,
}
#[cfg(test)]
tokio::task_local! {
    static TRANSIENT_REPLAY_BACKOFF_PROBE: TransientReplayBackoffProbe;
}
/// Exponential retry backoff from 400ms, capped at 10s.
fn transient_replay_backoff(streak: u32) -> std::time::Duration {
    #[cfg(test)]
    if let Ok(probe) = TRANSIENT_REPLAY_BACKOFF_PROBE.try_with(Clone::clone) {
        probe.entered.notify_one();
        return probe.delay;
    }
    let exp = streak.saturating_sub(1).min(5);
    std::time::Duration::from_millis((400u64 << exp).min(10_000))
}

pub(super) fn has_parallel_agent_write_batch(tool_use_list: &[&ToolUseBlock]) -> bool {
    tool_use_list
        .iter()
        .filter(|tool_use| {
            tool_use.name == rebon_tool::AGENT_TOOL_NAME
                && rebon_tool::agent_input_may_write(&tool_use.input)
        })
        .take(2)
        .count()
        > 1
}

fn extend_announced_tools(
    params: &QueryParams,
    announced_tools: &mut std::collections::HashSet<String>,
) {
    announced_tools.extend(params.tools.iter().map(|tool| tool.name.clone()));
    if params
        .tools
        .iter()
        .any(|tool| tool.name == rebon_tool::WORKFLOW_TOOL_NAME)
    {
        announced_tools.insert(rebon_tool::RUN_WORKFLOW_ALIAS.to_string());
    }
}

/// Start the sole owner of live turn control.
pub fn run_query(
    engine: Arc<Engine>,
    session: Arc<SessionHandle>,
    params: QueryParams,
    context: ToolContext,
    cancel: CancelToken,
) -> mpsc::UnboundedReceiver<QueryEvent> {
    let (raw_tx, rx) = mpsc::unbounded_channel();
    let tx = QueryEventSender::new(raw_tx, &params.turn_hooks);
    let context = match params.file_state_cache.as_ref() {
        Some(cache) => context.with_file_state_cache(cache.clone()),
        None if context.file_state_cache().is_none() => {
            context.with_file_state_cache(FileStateCache::new())
        }
        None => context,
    };
    let plugin = TurnControlPlugin {
        engine,
        session,
        params,
        context,
        cancel,
        tx,
    };
    plugin.bind_permission_events();
    tokio::spawn(plugin.run());
    rx
}

/// The only owner of a running query loop.
struct TurnControlPlugin {
    engine: Arc<Engine>,
    session: Arc<SessionHandle>,
    params: QueryParams,
    context: ToolContext,
    cancel: CancelToken,
    tx: QueryEventSender,
}

impl TurnControlPlugin {
    fn bind_permission_events(&self) {
        let tx = self.tx.clone();
        let bind = |broker: &dyn PermissionBroker| {
            if let Some(channel) = channel_permission_broker_from(broker) {
                channel.set_query_event_sender(Some(tx.clone()));
            }
        };
        if let Some(broker) = self.context.permission_broker() {
            bind(broker.as_ref());
        }
        bind(self.engine.permission_broker().as_ref());
    }

    async fn run(mut self) {
        loop {
            match self.drive_once().await {
                None => break,
                Some(messages) => {
                    self.session.reset_session();
                    release_request_policy_after_context_reset(
                        &self.engine,
                        &mut self.params,
                        &mut self.context,
                    );
                    self.params.messages = messages;
                }
            }
        }
    }
}

/// Ends session turn state on every exit path.
pub(super) struct TurnGuard {
    session: Arc<SessionHandle>,
}

impl Drop for TurnGuard {
    fn drop(&mut self) {
        self.session.end_turn();
    }
}

const MAX_AUTOMATIC_MAX_TOKEN_CONTINUATIONS: usize = 3;
const MAX_TOKEN_CONTINUATION_PROMPT: &str = "Continue exactly where the previous response stopped. Do not repeat any already emitted text. If you were emitting JSON or code, continue from the next character so the combined output remains valid.";

/// Re-asks per turn, in a row, for a response cut off mid-reasoning (see
/// [`reasoning_cut_off`]). Each re-ask turns thinking off, so it normally
/// acts; more cut-offs in a row means it cannot, and the turn ends as before.
const MAX_REASONING_CUT_OFF_REASKS: usize = 2;

/// How much of the cut-off reasoning the re-ask carries: its end, where the
/// plan it was converging on is. 48 000 characters is about 12 000 tokens,
/// once, on that request only.
const CARRIED_REASONING_CHARS: usize = 48_000;

/// A response that ran out of output tokens while still reasoning, before
/// any answer or tool call. The reasoning is all it holds, and when the
/// provider will not take an unsigned thinking block back, the continuation
/// in [`can_continue_after_max_tokens`] cannot replay it. Ending the turn
/// there ended the task with nothing done and nothing said, as a success.
/// Returns the reasoning, to hand the re-asked step as text.
fn reasoning_cut_off(message: &AssistantMessage) -> Option<String> {
    if !matches!(message.stop_reason, Some(StopReason::MaxTokens)) {
        return None;
    }
    let mut reasoning = String::new();
    for block in &message.content {
        match block {
            ApiContentBlock::Thinking(thinking) => reasoning.push_str(&thinking.thinking),
            ApiContentBlock::Text(text) if text.text.trim().is_empty() => {}
            _ => return None,
        }
    }
    (!reasoning.trim().is_empty()).then_some(reasoning)
}

/// Hand the re-asked step the reasoning its last response was cut off in,
/// as a note on the last user message of this request (history keeps no
/// copy). Only its last [`CARRIED_REASONING_CHARS`] characters go along.
fn attach_cut_off_reasoning(messages: &mut Vec<ApiMessage>, reasoning: &str) {
    let reasoning = reasoning.trim();
    let start = reasoning.len().saturating_sub(CARRIED_REASONING_CHARS);
    let start = (start..=reasoning.len())
        .find(|index| reasoning.is_char_boundary(*index))
        .unwrap_or(reasoning.len());
    let omitted = if start > 0 {
        "[earlier reasoning omitted]\n"
    } else {
        ""
    };
    let note = format!(
        "<system-reminder>\nYour last response ran out of output tokens while you were still \
         reasoning, before you answered or acted, so it was discarded. This is what you had \
         worked out:\n\n<reasoning>\n{omitted}{}\n</reasoning>\n\nDo not start that reasoning \
         over. Act on it now: make the next concrete move (a tool call, or your answer).\n\
         </system-reminder>",
        &reasoning[start..]
    );
    let block = ApiContentBlock::Text(TextBlock { text: note });
    match messages.last_mut() {
        Some(last) if last.role == Role::User => last.content.push(block),
        _ => messages.push(ApiMessage {
            role: Role::User,
            content: vec![block],
        }),
    }
}

#[cfg(test)]
pub(super) fn attach_cut_off_reasoning_for_test(messages: &mut Vec<ApiMessage>, reasoning: &str) {
    attach_cut_off_reasoning(messages, reasoning);
}

/// Re-asks spent on cut-off reasoning (see [`reasoning_cut_off`]), and the
/// reasoning the next request carries.
#[derive(Default)]
struct ReasoningCutOffs {
    in_a_row: usize,
    pending: Option<String>,
}

/// Continue only replayable truncated text/thinking output.
fn can_continue_after_max_tokens(
    message: &AssistantMessage,
    thinking_requires_signature: bool,
) -> bool {
    matches!(message.stop_reason, Some(StopReason::MaxTokens))
        && !message.content.is_empty()
        && message.content.iter().all(|block| match block {
            ApiContentBlock::Text(_) => true,
            ApiContentBlock::Thinking(thinking) => {
                !thinking_requires_signature
                    || thinking
                        .signature
                        .as_deref()
                        .is_some_and(|signature| !signature.is_empty())
                    || thinking
                        .data
                        .as_deref()
                        .is_some_and(|data| !data.is_empty())
            }
            _ => false,
        })
}

fn merge_continued_content(
    mut pending: Vec<ApiContentBlock>,
    current: Vec<ApiContentBlock>,
) -> Vec<ApiContentBlock> {
    pending.extend(current);
    pending
}

/// Rounds in a row a cut-off tool call is handed back to the model
/// before the turn stops. Every such round spends the whole output
/// budget, and a model that has not split the work after two retries
/// is repeating itself.
const MAX_TRUNCATED_TOOL_CALL_ROUNDS: usize = 2;

/// Tool uses that `max_tokens` cut off mid-input.
///
/// The accumulator keeps an input it could not parse as the raw
/// string, so on a `MaxTokens` message a non-object input is the
/// model's own evidence that the call never closed. Once the closing
/// brace was emitted the object parses, and that call is complete even
/// though the message was cut afterwards.
fn truncated_tool_use_ids(message: &AssistantMessage) -> Vec<String> {
    if !matches!(message.stop_reason, Some(StopReason::MaxTokens)) {
        return Vec::new();
    }
    message
        .tool_uses()
        .filter(|tool_use| !tool_use.input.is_object())
        .map(|tool_use| tool_use.id.clone())
        .collect()
}

/// Replace each cut-off input with an empty object so the message can
/// be replayed and persisted: Anthropic rejects a non-object `input`,
/// the Responses API would quote the fragment as a string, and neither
/// the model nor the transcript needs the bytes that were cut.
fn drop_truncated_tool_inputs(message: &mut AssistantMessage, truncated: &[String]) {
    for block in &mut message.content {
        if let ApiContentBlock::ToolUse(tool_use) = block {
            if truncated.contains(&tool_use.id) {
                tool_use.input = Value::Object(Default::default());
            }
        }
    }
}

/// The tool result the model reads for a call that was cut off.
fn truncated_tool_call_result(name: &str, max_tokens: u32) -> String {
    format!(
        "The `{name}` call was cut off by the output token limit (max_tokens = {max_tokens}) \
         before its input was complete, so it was not executed. Emit a smaller call: split the \
         work into several tool calls, and write long content in pieces."
    )
}

/// An Anchored Minimal promotion mid-turn brings the full transient context
/// (git status and the rest). It is not sent now: the only place left in this
/// turn is after the tool results, where it reads as the user speaking again.
/// The next turn sends it before its prompt, since nothing equal to it is in
/// history yet.
fn defer_promoted_transient_context(params: &mut QueryParams) {
    params.transient_context_message = None;
}

fn merge_transient_context(base: Option<String>, dynamic: Option<String>) -> Option<String> {
    match (base, dynamic) {
        (Some(base), Some(dynamic)) if !base.is_empty() && !dynamic.is_empty() => {
            Some(format!("{base}\n\n{dynamic}"))
        }
        (Some(base), _) if !base.is_empty() => Some(base),
        (_, Some(dynamic)) if !dynamic.is_empty() => Some(dynamic),
        _ => None,
    }
}

fn reserve_terminal_continuations(
    iteration: usize,
    max_iterations: usize,
    required_followups: usize,
    remaining: &mut usize,
) {
    let base_iterations_remaining = max_iterations.saturating_sub(iteration.saturating_add(1));
    let required_extensions = required_followups.saturating_sub(base_iterations_remaining);
    *remaining = (*remaining).max(required_extensions);
}

/// Avoid re-injecting an identical skill-listing reminder from replay history.
pub(crate) fn attachment_repeats_history(history: &[ApiMessage], message: &ApiMessage) -> bool {
    if message.role != Role::User || message.content.len() != 1 {
        return false;
    }
    let Some(ApiContentBlock::Text(block)) = message.content.first() else {
        return false;
    };
    if !crate::attachments::is_skill_listing_text(&block.text) {
        return false;
    }
    history.iter().any(|existing| {
        existing.role == Role::User
            && existing.content.len() == 1
            && matches!(
                existing.content.first(),
                Some(ApiContentBlock::Text(existing_block)) if existing_block.text == block.text
            )
    })
}

enum CompactFlow {
    Continue,
    NextIteration,
}

async fn compact_history(
    manager: &mut ContextManager,
    params: &QueryParams,
    session: &Arc<SessionHandle>,
    tx: &QueryEventSender,
    trigger: CompactTrigger,
    instructions: Option<&str>,
) -> (u32, u32, bool) {
    let _ = tx.send(QueryEvent::CompactingStarted {
        messages_before: manager.len(),
        manual: trigger == CompactTrigger::Manual,
    });
    let before_tokens = next_request_input_estimate(manager, params);
    let result =
        compact_with_tail_preservation(manager, params, session, trigger, 4, instructions).await;
    let after_tokens = next_request_input_estimate(manager, params);
    let _ = tx.send(QueryEvent::CompactingFinished {
        messages_after: manager.len(),
        used_model: result.used_model,
    });
    (before_tokens, after_tokens, result.new_baseline_required)
}

/// Report usage, microcompact, or fully compact after a tool round.
#[allow(clippy::too_many_arguments)]
async fn compact_after_tool_round(
    manager: &mut ContextManager,
    params: &QueryParams,
    client: &Arc<dyn ModelClient>,
    session: &Arc<SessionHandle>,
    tx: &QueryEventSender,
    message: &AssistantMessage,
    estimated_input_tokens: u32,
    wants_tools: bool,
    skip_auto_compact: &mut bool,
    pending_cache_miss_reason: &mut CacheMissReason,
) -> CompactFlow {
    if let Some(handle) = &params.prune_level {
        let budget_tokens = next_request_input_estimate(&manager, &params);
        handle.report_estimated_usage(budget_tokens);

        if !*skip_auto_compact {
            // already clear, nothing to do
        } else if !wants_tools {
            (*skip_auto_compact) = false;
        }

        // Rewriting old tool results is net-negative when it invalidates a
        // provider's long prefix-cache hit.
        let preserve_prefix_cache = client.prefix_cache_is_byte_exact()
            || rebon_api::should_preserve_prefix_cache(client.provider_name(), &params.model);

        if wants_tools
            && !*skip_auto_compact
            && handle.get() != rebon_api::PruneLevel::Off
            && !preserve_prefix_cache
            && handle.budget.should_microcompact()
            && !handle.budget.should_auto_compact_for_tokens(budget_tokens)
        {
            let target = handle.budget.microcompact_target();
            let cleared = manager.microcompact_tool_results(
                budget_tokens,
                target,
                /* protected_recent */ 4,
            );
            if cleared > 0 {
                tracing::info!(
                    cleared,
                    input_tokens = message.usage.input_tokens,
                    estimated_input_tokens,
                    budget_tokens,
                    target,
                    "turn_control: microcompact cleared old tool results to head off full compact"
                );
            }
        }

        if wants_tools
            && !*skip_auto_compact
            && handle.budget.should_auto_compact_for_tokens(budget_tokens)
            && mid_turn_compact_allowed(handle, params.max_tokens, budget_tokens)
        {
            let msg_count = manager.len();
            tracing::info!(
                input_tokens = message.usage.input_tokens,
                estimated_input_tokens,
                budget_tokens,
                threshold = handle.budget.auto_compact_threshold(),
                messages = msg_count,
                "turn_control: context budget exceeded, triggering active compact + session reset"
            );

            let (before_tokens, after_tokens, new_baseline_required) =
                compact_history(manager, params, session, tx, CompactTrigger::MidTurn, None).await;
            if new_baseline_required {
                (*pending_cache_miss_reason) = CacheMissReason::CompactReplacedMessages;
            }

            (*skip_auto_compact) = after_tokens >= before_tokens;
            if *skip_auto_compact {
                tracing::warn!(
                    before_tokens,
                    after_tokens,
                    "turn_control: compaction did not reduce estimated tokens, \
                     skipping auto-compact next iteration"
                );
            }

            if *skip_auto_compact {
                handle.budget.record_compact_failure();
            } else {
                handle.budget.record_compact_success();
            }

            manager.append_user_text(
                "[Your previous context was automatically compacted to fit within the context window. Please continue from where you left off. Do not repeat work already completed.]",
            );
            report_estimated_usage_after_compact(&manager, &params);

            return CompactFlow::NextIteration;
        }
    }
    CompactFlow::Continue
}

enum ToolRoundFlow {
    Ran {
        anchored_promoted: bool,
        /// Every call ran and reported success: no error, and no
        /// `"success": false` in its output.
        all_succeeded: bool,
    },
    Cancelled,
}

/// Dispatch tool calls in ordered stages (see [`super::tool_schedule`]) and
/// restore provider order.
#[allow(clippy::too_many_arguments)]
async fn run_tool_round(
    engine: &Arc<Engine>,
    manager: &mut ContextManager,
    params: &mut QueryParams,
    context: &mut ToolContext,
    cancel: &CancelToken,
    tx: &QueryEventSender,
    message: &AssistantMessage,
    announced_tools: &mut std::collections::HashSet<String>,
    truncated_tool_uses: &[String],
    auto_mode_classifier_transcript: &str,
) -> ToolRoundFlow {
    let tool_use_list: Vec<_> = message.tool_uses().collect();
    let parallel_agent_write_batch = has_parallel_agent_write_batch(&tool_use_list);
    let tool_batch_context = context
        .clone()
        .with_auto_mode_classifier_transcript(auto_mode_classifier_transcript)
        .with_parallel_agent_write_batch(parallel_agent_write_batch)
        .with_fresh_response_changes();
    let tools = engine.tool_resolver_for_context(&tool_batch_context);
    let mut cancelled_during_dispatch = false;

    if cancel.is_cancelled() {
        for tool_use in &tool_use_list {
            let _ = tx.send(QueryEvent::ToolDispatchResult {
                tool_use_id: tool_use.id.clone(),
                name: tool_use.name.clone(),
                outcome: Err("Interrupted by user".into()),
                error_presentation: None,
            });
        }
        cancelled_during_dispatch = true;
    }

    let mut indexed_results = Vec::new();
    if !cancelled_during_dispatch {
        let mut prepared = Vec::with_capacity(tool_use_list.len());
        for (i, tool_use) in tool_use_list.iter().enumerate() {
            let deferred_indexed = tool_batch_context
                .tool_search_index()
                .is_some_and(|index| index.contains_name(&tool_use.name));
            let deferred_available = deferred_indexed
                && (!params.capability_mode.is_minimal()
                    || tool_batch_context.is_deferred_tool_discovered(&tool_use.name));
            let filter_reject = !announced_tools.is_empty()
                && !announced_tools.contains(&tool_use.name)
                && !deferred_available;
            let truncated_input = truncated_tool_uses
                .contains(&tool_use.id)
                .then(|| truncated_tool_call_result(&tool_use.name, params.max_tokens));
            let call_context = if tool_use.name == rebon_tool::AGENT_TOOL_NAME {
                tool_use
                    .input
                    .get("context")
                    .and_then(|value| {
                        serde_json::from_value::<rebon_tool::ContextRequest>(value.clone()).ok()
                    })
                    .and_then(|context_request| {
                        build_parent_context_capsule_from_messages(
                            &context_request,
                            manager.messages(),
                        )
                    })
                    .map(|capsule| {
                        tool_batch_context
                            .clone()
                            .with_frozen_parent_context(capsule)
                    })
                    .unwrap_or_else(|| tool_batch_context.clone())
            } else {
                tool_batch_context.clone()
            };
            let concurrent = super::tool_schedule::call_is_concurrency_safe(
                tools.as_ref(),
                &tool_batch_context,
                &tool_use.name,
                &tool_use.input,
                parallel_agent_write_batch,
            );
            prepared.push(super::tool_schedule::PreparedToolCall {
                index: i,
                id: tool_use.id.clone(),
                name: tool_use.name.clone(),
                input: tool_use.input.clone(),
                context: call_context,
                truncated_input,
                filter_reject,
                concurrent,
            });
        }
        indexed_results =
            super::tool_schedule::run_staged(engine, prepared, tx, cancel, &params.policy).await;
    }

    // Notify synchronously while folding results back into provider order.
    let all_succeeded = indexed_results.len() == tool_use_list.len()
        && indexed_results.iter().all(|(_, _, _, outcome)| {
            outcome
                .as_ref()
                .is_ok_and(|value| value.get("success").and_then(Value::as_bool) != Some(false))
        });
    let mut tool_results: Vec<ApiContentBlock> = Vec::new();
    for (i, tool_use_id, tool_name, outcome) in &indexed_results {
        let tool_input = tool_use_list.get(*i).map(|tool_use| &tool_use.input);
        tx.dispatch_tool_result(tool_name, outcome.as_ref().ok(), params);
        let permission_extra_text = outcome
            .as_ref()
            .ok()
            .and_then(|value| value.get("permissionExtraText"))
            .and_then(Value::as_str);
        let (mut content, is_error) = match outcome {
            Ok(value) => (
                compact_tool_result_for_model_with_call_id(
                    tool_name,
                    Some(tool_use_id.as_str()),
                    tool_input,
                    value,
                    Some(tools.as_ref()),
                ),
                false,
            ),
            Err(err) => (
                ToolResultContent::text(truncate_tool_result_content_with_spill(
                    err.model_message.clone(),
                    Some((Some(tool_use_id.as_str()), tool_name)),
                )),
                true,
            ),
        };
        append_permission_extra_text_to_tool_result(&mut content, permission_extra_text);
        tool_results.push(ApiContentBlock::ToolResult(ToolResultBlock {
            tool_use_id: tool_use_id.clone(),
            content,
            is_error,
        }));
    }

    if indexed_results.iter().any(|(_, _, _, outcome)| {
        outcome
            .as_ref()
            .err()
            .map(|error| error.model_message == "Interrupted by user")
            .unwrap_or(false)
    }) && cancel.is_cancelled()
    {
        cancelled_during_dispatch = true;
    }
    if cancelled_during_dispatch {
        let _ = tx.send(QueryEvent::Cancelled);
        return ToolRoundFlow::Cancelled;
    }
    let anchored_promoted = apply_anchored_minimal_promotion(params, context);
    if anchored_promoted {
        extend_announced_tools(&params, announced_tools);
    }

    if params.capability_mode.is_minimal() || anchored_promoted {
        if let Some(index) = context.tool_search_index() {
            for name in context.discovered_deferred_tool_names() {
                if promote_discovered_tool(&mut params.tools, index, &name) {
                    announced_tools.insert(name);
                }
            }
        }
    }

    manager.push_tool_results(tool_results);
    ToolRoundFlow::Ran {
        anchored_promoted,
        all_succeeded,
    }
}

/// The task-list tools a final response may call without needing another
/// request: what they return is a confirmation, not something to act on.
const BOOKKEEPING_TOOLS: &[&str] = &["TaskUpdate", "TodoWrite"];

/// Whether `message` is a final answer that only keeps the books: text for
/// the user, and no call but task-list updates. Asking the model again after
/// those calls buys nothing but a "done".
fn is_bookkeeping_tail(message: &AssistantMessage, truncated_tool_uses: &[String]) -> bool {
    let mut tool_uses = message.tool_uses().peekable();
    truncated_tool_uses.is_empty()
        && matches!(
            message.stop_reason,
            None | Some(StopReason::ToolUse) | Some(StopReason::EndTurn)
        )
        && tool_uses.peek().is_some()
        && tool_uses.all(|tool_use| BOOKKEEPING_TOOLS.contains(&tool_use.name.as_str()))
        && message.content.iter().any(
            |block| matches!(block, ApiContentBlock::Text(text) if !text.text.trim().is_empty()),
        )
}

/// A bookkeeping tail's answer as the turn's final message: its text, ended.
fn bookkeeping_tail_answer(message: &AssistantMessage) -> AssistantMessage {
    AssistantMessage {
        content: message
            .content
            .iter()
            .filter(|block| matches!(block, ApiContentBlock::Text(_)))
            .cloned()
            .collect(),
        stop_reason: Some(StopReason::EndTurn),
        ..message.clone()
    }
}

enum StopReasonFlow {
    Ran,
    NextIteration,
    Stop,
}

/// What one drive keeps about how its turn may still be extended past its
/// last answer.
#[derive(Debug, Default)]
struct TerminalState {
    /// Iterations granted past `max_iterations` for continuations a turn
    /// hook or a Stop hook asked for.
    continuations_remaining: usize,
    /// How many times a Stop hook has kept this turn going.
    stop_hook_continuations: usize,
}

/// How many times Stop hooks may keep one turn going. A hook is told it
/// already did (`stop_hook_active`) and is expected to let the turn end; one
/// that never does still ends it here.
pub(crate) const MAX_STOP_HOOK_CONTINUATIONS: usize = 3;

/// The wire name of a stop reason (`end_turn`), as hooks read it.
fn stop_reason_name(reason: &StopReason) -> Option<String> {
    serde_json::to_value(reason)
        .ok()
        .and_then(|value| value.as_str().map(str::to_owned))
}

/// The Stop event at a turn's natural end, the main agent's (a sub-agent's
/// end is its spawner's `SubagentStop`): `Some(reason)` when a hook keeps the
/// turn going, to be read by the model as the person's next words.
///
/// A subscriber that gives no answer is dropped rather than refusing: here a
/// refusal is the harm, a model kept running on a hook's silence.
async fn stop_gate(
    params: &QueryParams,
    message: &AssistantMessage,
    stop_reason: Option<&StopReason>,
    stop_hook_active: bool,
) -> Option<String> {
    if params.policy.agent().is_some() {
        return None;
    }
    let verdict = params
        .policy
        .emit_with(
            crate::policy_seat::HookEventPayload::Stop {
                stop_reason: stop_reason.and_then(stop_reason_name),
                last_assistant_message: Some(message.text()),
                stop_hook_active,
            },
            crate::policy_seat::OnSilence::Drop,
        )
        .await;
    match verdict.denial() {
        Some(reason) => Some(reason.to_string()),
        None => crate::hooks::apply_stop_effects(verdict.effects()).err(),
    }
}

/// Settle cancellation, continuation, and terminal subscribers.
#[allow(clippy::too_many_arguments)]
async fn settle_stop_reason(
    manager: &mut ContextManager,
    params: &mut QueryParams,
    context: &mut ToolContext,
    client: &Arc<dyn ModelClient>,
    cancel: &CancelToken,
    tx: &QueryEventSender,
    message: &AssistantMessage,
    iteration: usize,
    wants_tools: bool,
    total_usage: &mut Usage,
    stop_reason_final: &mut Option<StopReason>,
    terminal: &mut TerminalState,
) -> StopReasonFlow {
    // Preserve partial tool-use transcript validity on cancellation.
    if cancel.is_cancelled() {
        for tool_use in message.tool_uses() {
            let _ = tx.send(QueryEvent::ToolDispatchResult {
                tool_use_id: tool_use.id.clone(),
                name: tool_use.name.clone(),
                outcome: Err("Interrupted by user".into()),
                error_presentation: None,
            });
        }
        let _ = tx.send(QueryEvent::Cancelled);
        return StopReasonFlow::Stop;
    }

    if !wants_tools {
        return end_turn_or_continue(
            manager,
            params,
            context,
            client,
            tx,
            message,
            iteration,
            total_usage,
            stop_reason_final,
            terminal,
        )
        .await;
    }
    StopReasonFlow::Ran
}

/// The terminal waterfall for a response that would end the turn: the turn
/// hooks, then the Stop hooks, then `Done`. Never [`StopReasonFlow::Ran`].
#[allow(clippy::too_many_arguments)]
async fn end_turn_or_continue(
    manager: &mut ContextManager,
    params: &mut QueryParams,
    context: &mut ToolContext,
    client: &Arc<dyn ModelClient>,
    tx: &QueryEventSender,
    message: &AssistantMessage,
    iteration: usize,
    total_usage: &mut Usage,
    stop_reason_final: &mut Option<StopReason>,
    terminal: &mut TerminalState,
) -> StopReasonFlow {
    // The ordered terminal waterfall stops at its first continuation.
    tx.dispatch_turn_end(
        message,
        iteration,
        manager.messages(),
        &context.task_list_id(),
        params,
    );
    let applied = tx.take_writeback().apply_to_params(params);
    if let Some(followups) = applied.continue_followups {
        tracing::info!("turn hook requested another iteration");
        if params.next_tool_choice.is_some() && !client.supports_forced_tool_choice() {
            params.next_tool_choice = None;
            tracing::debug!(
                provider = client.provider_name(),
                "turn hook requested forced tool_choice but provider does not advertise support"
            );
        }
        reserve_terminal_continuations(
            iteration,
            params.max_iterations,
            followups,
            &mut terminal.continuations_remaining,
        );
        // Usage precedes the terminal phase's writebacks.
        manager.set_usage_baseline(message.usage.context_input_tokens());
        commit_turn_hook_writeback(manager, context, tx, iteration + 1, applied);
        return StopReasonFlow::NextIteration;
    }
    commit_turn_hook_writeback(manager, context, tx, iteration + 1, applied);
    // The turn's own Stop event: a hook may keep it going, its reason the
    // model's next user message, as Claude Code's Stop hooks do.
    if let Some(reason) = stop_gate(
        params,
        message,
        stop_reason_final.as_ref(),
        terminal.stop_hook_continuations > 0,
    )
    .await
    {
        if terminal.stop_hook_continuations < MAX_STOP_HOOK_CONTINUATIONS {
            terminal.stop_hook_continuations += 1;
            tracing::info!(%reason, "a Stop hook kept the turn going");
            reserve_terminal_continuations(
                iteration,
                params.max_iterations,
                1,
                &mut terminal.continuations_remaining,
            );
            manager.set_usage_baseline(message.usage.context_input_tokens());
            manager.push_message(ApiMessage {
                role: Role::Assistant,
                content: message.content.clone(),
            });
            manager.push_message(ApiMessage::user_text(reason));
            return StopReasonFlow::NextIteration;
        }
        tracing::warn!(
            %reason,
            times = terminal.stop_hook_continuations,
            "Stop hooks kept refusing to let the turn end; ending it"
        );
    }
    let _ = tx.send(QueryEvent::Done {
        final_message: message.clone(),
        stop_reason: stop_reason_final.clone().unwrap_or(StopReason::EndTurn),
        total_usage: *total_usage,
    });
    StopReasonFlow::Stop
}

enum StreamOutcomeFlow {
    Ran {
        message: AssistantMessage,
        wants_tools: bool,
        /// Tool uses `max_tokens` cut short; the tool round answers
        /// them with an error instead of running them.
        truncated_tool_uses: Vec<String>,
    },
    NextIteration,
    Stop,
}

/// Finalize a successful stream and decide continuation.
#[allow(clippy::too_many_arguments)]
async fn settle_stream_outcome(
    manager: &mut ContextManager,
    params: &mut QueryParams,
    context: &mut ToolContext,
    client: &Arc<dyn ModelClient>,
    tx: &QueryEventSender,
    accumulator: MessageAccumulator,
    iteration: usize,
    announced_tools: &mut std::collections::HashSet<String>,
    total_usage: &mut Usage,
    stop_reason_final: &mut Option<StopReason>,
    pending_max_token_content: &mut Option<Vec<ApiContentBlock>>,
    automatic_max_token_continuations: &mut usize,
    reasoning_cut_offs: &mut ReasoningCutOffs,
    truncated_tool_call_rounds: &mut usize,
    transient_replay_streak: &mut u32,
    request_cache_trace_context: &Option<rebon_api::CacheTraceContext>,
    last_message: &mut Option<AssistantMessage>,
) -> StreamOutcomeFlow {
    (*transient_replay_streak) = 0;

    let mut message = accumulator.finish();
    (*total_usage).merge(&message.usage);
    if let Some(handle) = &params.prune_level {
        handle.report_usage(message.usage.context_input_tokens());
    }
    tx.emit_cache_trace(&CacheTraceEvent::RequestUsage {
        model: &params.model,
        usage: &message.usage,
        cache_trace_context: request_cache_trace_context.as_ref(),
    });
    let truncated_tool_uses = truncated_tool_use_ids(&message);
    if truncated_tool_uses.is_empty() {
        (*truncated_tool_call_rounds) = 0;
    } else {
        // The provider-side continuation would point at a response whose
        // function_call never closed; the next request replays the local
        // history, where the call is paired with the error it gets below.
        client.invalidate_previous_response_id();
        drop_truncated_tool_inputs(&mut message, &truncated_tool_uses);
        if *truncated_tool_call_rounds >= MAX_TRUNCATED_TOOL_CALL_ROUNDS {
            tracing::warn!(
                model = %params.model,
                rounds = *truncated_tool_call_rounds + 1,
                "turn_control: model kept emitting tool calls that hit max_tokens; stopping the turn"
            );
            // Commit the message ahead of its results so the transcript
            // pairs every tool_use with the error that answers it.
            if tx
                .send(QueryEvent::IterationComplete {
                    iteration,
                    message: message.clone(),
                })
                .is_err()
            {
                return StreamOutcomeFlow::Stop;
            }
            let reason = format!(
                "Model output was truncated while emitting a tool call {} times in a row; the tool calls in this response were not executed. Increase the output token budget or ask for the work in smaller steps.",
                MAX_TRUNCATED_TOOL_CALL_ROUNDS + 1
            );
            for tool_use in message.tool_uses() {
                let _ = tx.send(QueryEvent::ToolDispatchResult {
                    tool_use_id: tool_use.id.clone(),
                    name: tool_use.name.clone(),
                    outcome: Err(reason.clone()),
                    error_presentation: None,
                });
            }
            let _ = tx.send(QueryEvent::Error(reason));
            return StreamOutcomeFlow::Stop;
        }
        (*truncated_tool_call_rounds) += 1;
        tracing::warn!(
            model = %params.model,
            round = *truncated_tool_call_rounds,
            max_rounds = MAX_TRUNCATED_TOOL_CALL_ROUNDS,
            tool_uses = ?truncated_tool_uses,
            "turn_control: max_tokens cut a tool call short; handing it back to the model as a tool error"
        );
    }

    if can_continue_after_max_tokens(&message, client.thinking_replay_requires_signature())
        && *automatic_max_token_continuations < MAX_AUTOMATIC_MAX_TOKEN_CONTINUATIONS
    {
        // Do not schedule a continuation beyond the final base iteration.
        if iteration + 1 < params.max_iterations {
            tracing::warn!(
                model = %params.model,
                continuation = (*automatic_max_token_continuations) + 1,
                max_continuations = MAX_AUTOMATIC_MAX_TOKEN_CONTINUATIONS,
                "turn_control: model hit max_tokens; requesting an automatic continuation"
            );
            (*pending_max_token_content) = Some(match (*pending_max_token_content).take() {
                Some(pending) => merge_continued_content(pending, message.content.clone()),
                None => message.content.clone(),
            });
            manager.set_usage_baseline(message.usage.context_input_tokens());
            manager.push_message(ApiMessage {
                role: Role::Assistant,
                content: message.content.clone(),
            });
            manager.push_message(ApiMessage::user_text(MAX_TOKEN_CONTINUATION_PROMPT));
            (*automatic_max_token_continuations) += 1;
            return StreamOutcomeFlow::NextIteration;
        }
        tracing::warn!(
            model = %params.model,
            "turn_control: model hit max_tokens on the final iteration; emitting the truncated response instead of continuing"
        );
    }

    if pending_max_token_content.is_none() {
        if let Some(reasoning) = reasoning_cut_off(&message) {
            if reasoning_cut_offs.in_a_row < MAX_REASONING_CUT_OFF_REASKS
                && iteration + 1 < params.max_iterations
            {
                reasoning_cut_offs.in_a_row += 1;
                tracing::warn!(
                    model = %params.model,
                    reask = reasoning_cut_offs.in_a_row,
                    max_reasks = MAX_REASONING_CUT_OFF_REASKS,
                    reasoning_chars = reasoning.len(),
                    "turn_control: max_tokens cut the response off mid-reasoning; re-asking the step without thinking, carrying the reasoning"
                );
                reasoning_cut_offs.pending = Some(reasoning);
                return StreamOutcomeFlow::NextIteration;
            }
        } else {
            reasoning_cut_offs.in_a_row = 0;
        }
    }

    if let Some(pending) = (*pending_max_token_content).take() {
        message.content = merge_continued_content(pending, message.content);
    }
    (*automatic_max_token_continuations) = 0;

    if tx
        .send(QueryEvent::IterationComplete {
            iteration,
            message: message.clone(),
        })
        .is_err()
    {
        return StreamOutcomeFlow::Stop;
    }

    (*stop_reason_final) = message.stop_reason.clone();
    (*last_message) = Some(message.clone());

    let wants_tools =
        matches!(message.stop_reason, Some(StopReason::ToolUse)) || message.has_tool_use();
    if !wants_tools
        && anchored_minimal_content_has_anchor(&Role::Assistant, &message.content)
        && apply_anchored_minimal_promotion(params, context)
    {
        defer_promoted_transient_context(params);
        extend_announced_tools(&params, announced_tools);
    }
    StreamOutcomeFlow::Ran {
        message,
        wants_tools,
        truncated_tool_uses,
    }
}

enum PreTurnCompactFlow {
    Ran {
        estimated_input_tokens: u32,
        cache_miss_reason: CacheMissReason,
    },
    NextIteration,
}

/// Handle manual, token-target, and pre-turn auto-compaction.
#[allow(clippy::too_many_arguments)]
async fn compact_before_request(
    manager: &mut ContextManager,
    params: &mut QueryParams,
    session: &Arc<SessionHandle>,
    tx: &QueryEventSender,
    iteration: usize,
    skip_auto_compact: &mut bool,
    pending_cache_miss_reason: &mut CacheMissReason,
) -> PreTurnCompactFlow {
    params.max_tokens = cap_max_tokens_for_model(params.max_tokens, params.prune_level.as_ref());
    // A cold-resume floor belongs to the turn's first request only. Take it
    // before the manual branch so a `/compact` in that slot consumes it too.
    let cold_resume_floor = if iteration == 0 {
        params
            .prune_level
            .as_ref()
            .and_then(|handle| handle.budget.take_compact_once_if_at_least())
    } else {
        None
    };
    let (manual_compact_requested, manual_compact_instructions) = params
        .prune_level
        .as_ref()
        .map(|handle| handle.budget.take_compact_once_with_instructions())
        .unwrap_or((false, None));
    if manual_compact_requested {
        let msg_count = manager.len();
        tracing::info!(
            messages = msg_count,
            "turn_control: manual /compact requested, triggering active compact + session reset"
        );

        let (before_tokens, after_tokens, new_baseline_required) = compact_history(
            manager,
            params,
            session,
            tx,
            CompactTrigger::Manual,
            manual_compact_instructions.as_deref(),
        )
        .await;
        if new_baseline_required {
            (*pending_cache_miss_reason) = CacheMissReason::CompactReplacedMessages;
        }

        (*skip_auto_compact) = after_tokens >= before_tokens;
        if *skip_auto_compact {
            tracing::warn!(
                before_tokens,
                after_tokens,
                "turn_control: manual compaction did not reduce estimated tokens, skipping auto-compact next iteration"
            );
        }

        report_estimated_usage_after_compact(&manager, &params);

        return PreTurnCompactFlow::NextIteration;
    }

    let estimated_input_tokens = next_request_input_estimate(&manager, &params);
    let mut cache_miss_reason =
        std::mem::replace(&mut (*pending_cache_miss_reason), CacheMissReason::None);
    let hard_guard_target =
        hard_context_guard_target(params.prune_level.as_ref(), params.max_tokens);
    let exceeds_hard_guard =
        hard_guard_target.is_some_and(|target| estimated_input_tokens > target);
    let pre_turn_budget_tokens = if iteration == 0 {
        params
            .prune_level
            .as_ref()
            .map(|handle| std::cmp::max(estimated_input_tokens, handle.budget.last_input_tokens()))
    } else {
        Some(estimated_input_tokens)
    };
    let has_auto_compact_cap = params
        .prune_level
        .as_ref()
        .and_then(|handle| handle.budget.auto_compact_token_limit())
        .is_some();
    // The prompt cache is gone after a long idle, so the first request pays
    // full price for the history anyway; summarise it instead once it is
    // large enough to be worth it. Same gates as auto-compact, lower bar.
    let cold_resume_compact = cold_resume_floor.is_some_and(|floor| {
        pre_turn_budget_tokens.is_some_and(|tokens| tokens >= floor)
            && params
                .prune_level
                .as_ref()
                .is_some_and(|handle| handle.budget.auto_compact_allowed())
    });
    // 硬裁剪会丢失摘要需要的原文；即使自动阈值较高，也先在同一次请求前尝试摘要。
    // 当存在绝对压缩上限（例如 272k 阶梯价 244.8k 默认上限或显式 autoCompactTokenLimit）时，
    // 主循环任意 iteration 发请求前都必须校验，防止挂钩注入、续写或大工具返回把单次请求推过红线。
    let pre_turn_auto_compact = (iteration == 0 || exceeds_hard_guard || has_auto_compact_cap)
        && !*skip_auto_compact
        && (cold_resume_compact
            || params.prune_level.as_ref().is_some_and(|handle| {
                let tokens = pre_turn_budget_tokens.unwrap_or_default();
                let tokens = if exceeds_hard_guard {
                    tokens.max(handle.budget.auto_compact_threshold())
                } else {
                    tokens
                };
                handle.budget.should_auto_compact_for_tokens(tokens)
            }));
    if pre_turn_auto_compact {
        let msg_count = manager.len();
        if manager.is_empty() {
            // Nothing to compact.
        } else {
            if cold_resume_compact {
                tracing::info!(
                    messages = msg_count,
                    floor = cold_resume_floor.unwrap_or_default(),
                    budget_tokens = pre_turn_budget_tokens.unwrap_or_default(),
                    "turn_control: cold resume, compacting history the expired prompt cache would resend"
                );
            } else {
                tracing::info!(
                    messages = msg_count,
                    iteration,
                    threshold = params
                        .prune_level
                        .as_ref()
                        .map(|handle| handle.budget.auto_compact_threshold())
                        .unwrap_or_default(),
                    estimated_input_tokens,
                    budget_tokens = pre_turn_budget_tokens.unwrap_or_default(),
                    "turn_control: pre-request context budget exceeded, compacting prior history"
                );
            }

            let trigger = if iteration == 0 {
                CompactTrigger::AutoPreTurn
            } else {
                CompactTrigger::MidTurn
            };
            let (before_tokens, after_tokens, new_baseline_required) =
                compact_history(manager, params, session, tx, trigger, None).await;
            if new_baseline_required {
                cache_miss_reason = CacheMissReason::CompactReplacedMessages;
            }

            (*skip_auto_compact) = after_tokens >= before_tokens;
            if let Some(handle) = &params.prune_level {
                if *skip_auto_compact {
                    handle.budget.record_compact_failure();
                } else {
                    handle.budget.record_compact_success();
                }
            }
            if *skip_auto_compact {
                tracing::warn!(
                    before_tokens,
                    after_tokens,
                    "turn_control: pre-turn compaction did not reduce estimated tokens, skipping auto-compact next iteration"
                );
            }
            report_estimated_usage_after_compact(&manager, &params);
        }
    }
    let estimated_input_tokens = next_request_input_estimate(&manager, &params);
    if let Some(target_tokens) = hard_guard_target {
        if estimated_input_tokens > target_tokens {
            let history_target_tokens =
                history_target_for_request_budget(&manager, &params, target_tokens);
            let report = manager.truncate_for_token_budget(
                history_target_tokens,
                REPLAY_MAX_TAIL_MESSAGES,
                min_tail_messages_preserving_runtime_context(
                    manager.messages(),
                    REPLAY_MIN_TAIL_MESSAGES,
                ),
            );
            if report.changed() {
                tracing::info!(
                    before_tokens = report.before_tokens,
                    after_tokens = report.after_tokens,
                    before_messages = report.before_messages,
                    after_messages = report.after_messages,
                    target_tokens = history_target_tokens,
                    request_target_tokens = target_tokens,
                    "turn_control: hard context guard pruned history before request"
                );
                session.invalidate_continuation();
                cache_miss_reason = CacheMissReason::HardContextGuardTruncated;
                report_estimated_usage_after_compact(&manager, &params);
            }
        }
    }
    PreTurnCompactFlow::Ran {
        estimated_input_tokens: next_request_input_estimate(&manager, &params),
        cache_miss_reason,
    }
}

enum StreamDrainFlow {
    Ran { accumulator: MessageAccumulator },
    NextIteration,
    Stop,
}

/// Open and drain one model stream with retry/cancel handling.
#[allow(clippy::too_many_arguments)]
async fn open_and_drain_stream(
    manager: &mut ContextManager,
    params: &mut QueryParams,
    session: &Arc<SessionHandle>,
    client: &Arc<dyn ModelClient>,
    cancel: &CancelToken,
    tx: &QueryEventSender,
    request: rebon_api::CreateMessageRequest,
    context_overflow_retried: &mut bool,
    last_request_failure: &mut Option<String>,
    transient_replay_streak: &mut u32,
    pending_cache_miss_reason: &mut CacheMissReason,
) -> StreamDrainFlow {
    let mut stream = match tokio::select! {
        biased;
        _ = cancel.notified() => {
            let _ = tx.send(QueryEvent::Cancelled);
            return StreamDrainFlow::Stop;
        }
        result = client.create_message_stream(request) => result,
    } {
        Ok(s) => {
            (*last_request_failure) = None;
            s
        }
        Err(ref err) if err.context_overflow().is_some() && !*context_overflow_retried => {
            tracing::warn!(
                error = %err,
                "turn_control: context overflow at request level, \
                 invalidating previous_response_id, shrinking context, and retrying"
            );
            session.invalidate_continuation();
            (*pending_cache_miss_reason) = CacheMissReason::OverflowInvalidatedPreviousResponseId;
            shrink_context_for_overflow_retry(manager, &params, &session);
            (*context_overflow_retried) = true;
            return StreamDrainFlow::NextIteration;
        }
        // A retry layer in the client has already retried this one with
        // backoff; replaying it here would multiply its attempts, not
        // add a different one. Replays stay for clients without one, and
        // for failures after the stream opened, which no layer below can
        // retry.
        Err(err) if err.is_transient() && !client.capabilities().retries_transient_errors => {
            (*last_request_failure) = Some(format!("model stream start failed: {err}"));
            (*transient_replay_streak) += 1;
            if (*transient_replay_streak) > MAX_TRANSIENT_REPLAYS {
                let _ = tx.send(QueryEvent::Error(format!(
                    "model stream start failed {MAX_TRANSIENT_REPLAYS} times in a row; giving up: {err}"
                )));
                return StreamDrainFlow::Stop;
            }
            tracing::warn!(
                error = %err,
                attempt = (*transient_replay_streak),
                max_attempts = MAX_TRANSIENT_REPLAYS,
                "turn_control: stream start failed before visible output, retrying with full replay"
            );
            session.invalidate_continuation();
            (*pending_cache_miss_reason) = CacheMissReason::RetryWithoutPreviousResponseId;
            tokio::select! {
                biased;
                _ = cancel.notified() => {
                    let _ = tx.send(QueryEvent::Cancelled);
                    return StreamDrainFlow::Stop;
                }
                _ = tokio::time::sleep(transient_replay_backoff(*transient_replay_streak)) => {}
            }
            return StreamDrainFlow::NextIteration;
        }
        Err(err) => {
            if err.context_overflow().is_some() {
                tracing::warn!(
                    error = %err,
                    "turn_control: context overflow persisted after retry; applying emergency shrink for next turn"
                );
                session.invalidate_continuation();
                shrink_context_for_overflow_retry(manager, &params, &session);
                (*pending_cache_miss_reason) =
                    CacheMissReason::OverflowInvalidatedPreviousResponseId;
                (*context_overflow_retried) = false;
                return StreamDrainFlow::NextIteration;
            }
            let _ = tx.send(QueryEvent::Error(format!(
                "model stream start failed: {err}"
            )));
            return StreamDrainFlow::Stop;
        }
    };

    let mut accumulator = MessageAccumulator::new();
    let mut visible_output_started = false;
    loop {
        // Finish the partial message instead of discarding it on cancel.
        if cancel.is_cancelled() {
            break;
        }
        let next = tokio::select! {
            biased;
            _ = cancel.notified() => None,
            next = stream.next() => next,
        };
        let event = match next {
            Some(Ok(event)) => event,
            Some(Err(ref err))
                if err.context_overflow().is_some() && !*context_overflow_retried =>
            {
                tracing::warn!(
                    error = %err,
                    "turn_control: context overflow in stream, \
                     invalidating previous_response_id, shrinking context, and retrying"
                );
                session.invalidate_continuation();
                (*pending_cache_miss_reason) =
                    CacheMissReason::OverflowInvalidatedPreviousResponseId;
                shrink_context_for_overflow_retry(manager, &params, &session);
                (*context_overflow_retried) = true;
                return StreamDrainFlow::NextIteration;
            }
            Some(Err(err)) if err.is_transient() && !visible_output_started => {
                (*last_request_failure) = Some(format!("model stream error: {err}"));
                (*transient_replay_streak) += 1;
                if (*transient_replay_streak) > MAX_TRANSIENT_REPLAYS {
                    let _ = tx.send(QueryEvent::Error(format!(
                        "model stream failed {MAX_TRANSIENT_REPLAYS} times in a row without producing output; giving up: {err}"
                    )));
                    return StreamDrainFlow::Stop;
                }
                tracing::warn!(
                    error = %err,
                    attempt = (*transient_replay_streak),
                    max_attempts = MAX_TRANSIENT_REPLAYS,
                    "turn_control: stream failed before visible output, retrying with full replay"
                );
                session.invalidate_continuation();
                (*pending_cache_miss_reason) = CacheMissReason::RetryWithoutPreviousResponseId;
                tokio::select! {
                    biased;
                    _ = cancel.notified() => {
                        let _ = tx.send(QueryEvent::Cancelled);
                        return StreamDrainFlow::Stop;
                    }
                    _ = tokio::time::sleep(transient_replay_backoff(*transient_replay_streak)) => {}
                }
                return StreamDrainFlow::NextIteration;
            }
            Some(Err(err)) => {
                if err.context_overflow().is_some() {
                    tracing::warn!(
                        error = %err,
                        "turn_control: context overflow persisted after stream retry; applying emergency shrink for next turn"
                    );
                    session.invalidate_continuation();
                    shrink_context_for_overflow_retry(manager, &params, &session);
                    (*pending_cache_miss_reason) =
                        CacheMissReason::OverflowInvalidatedPreviousResponseId;
                    (*context_overflow_retried) = false;
                    return StreamDrainFlow::NextIteration;
                }
                let _ = tx.send(QueryEvent::Error(format!("model stream error: {err}")));
                return StreamDrainFlow::Stop;
            }
            None => break,
        };
        if tx.send(QueryEvent::Stream(event.clone())).is_err() {
            return StreamDrainFlow::Stop;
        }
        match &event {
            StreamEvent::ContentBlockDelta { delta, .. } => match delta {
                rebon_api::ContentBlockDelta::TextDelta { text } if !text.is_empty() => {
                    visible_output_started = true;
                }
                rebon_api::ContentBlockDelta::ThinkingDelta { thinking }
                    if !thinking.is_empty() =>
                {
                    visible_output_started = true;
                }
                rebon_api::ContentBlockDelta::InputJsonDelta { partial_json }
                    if !partial_json.is_empty() =>
                {
                    visible_output_started = true;
                }
                rebon_api::ContentBlockDelta::ImageDataDelta { b64_json, .. }
                    if !b64_json.is_empty() =>
                {
                    visible_output_started = true;
                }
                _ => {}
            },
            StreamEvent::ContentBlockStart { content_block, .. } => match content_block {
                rebon_api::ContentBlockStart::ToolUse { .. }
                | rebon_api::ContentBlockStart::ServerToolUse { .. }
                | rebon_api::ContentBlockStart::ImageGeneration { .. } => {
                    visible_output_started = true;
                }
                _ => {}
            },
            _ => {}
        }
        if let Err(err) = accumulator.apply(&event) {
            let _ = tx.send(QueryEvent::Error(format!(
                "accumulator rejected event: {err}"
            )));
            return StreamDrainFlow::Stop;
        }
    }
    StreamDrainFlow::Ran { accumulator }
}

enum PostRoundFlow {
    Ran,
    NextIteration,
    Reset(Vec<ApiMessage>),
}

/// Apply ordered post-tool-round control phases.
#[allow(clippy::too_many_arguments)]
async fn finish_tool_round(
    manager: &mut ContextManager,
    params: &mut QueryParams,
    context: &mut ToolContext,
    session: &Arc<SessionHandle>,
    client: &Arc<dyn ModelClient>,
    tx: &QueryEventSender,
    message: &AssistantMessage,
    iteration: usize,
    wants_tools: bool,
    anchored_promoted: bool,
    estimated_input_tokens: u32,
    skip_auto_compact: &mut bool,
    pending_cache_miss_reason: &mut CacheMissReason,
) -> PostRoundFlow {
    if anchored_promoted {
        defer_promoted_transient_context(params);
    }

    let hook_writeback = tx.dispatch_tool_round(message, iteration, params).await;
    let _ = apply_turn_hook_writeback(manager, params, context, tx, iteration + 1, hook_writeback);

    if let Some(poller) = params.attachment_poller.as_ref() {
        // Reset requires a fresh provider session, not an in-loop history swap.
        if let Some(reset_messages) = poller.poller.take_context_reset() {
            // Expose plan text in the cleared transcript.
            let plan = reset_messages.first().and_then(|msg| {
                msg.content.iter().find_map(|block| match block {
                    rebon_api::ContentBlock::Text(text) => text
                        .text
                        .strip_prefix("Implement the following plan:\n\n")
                        .map(str::to_owned)
                        .or_else(|| Some(text.text.clone())),
                    _ => None,
                })
            });
            let _ = tx.send(QueryEvent::ContextReset {
                messages: reset_messages.clone(),
                plan,
            });
            return PostRoundFlow::Reset(reset_messages);
        } else if iteration + 1 < params.max_iterations {
            let writeback = tx.dispatch_attachment_poll(
                AttachmentPollPhase::Regular,
                (iteration as u64).saturating_add(1),
                manager.messages(),
                params.attachment_poller.as_ref(),
            );
            let _ =
                apply_turn_hook_writeback(manager, params, context, tx, iteration + 1, writeback);
        }
    }

    if matches!(
        compact_after_tool_round(
            manager,
            &params,
            &client,
            &session,
            &tx,
            &message,
            estimated_input_tokens,
            wants_tools,
            skip_auto_compact,
            pending_cache_miss_reason,
        )
        .await,
        CompactFlow::NextIteration
    ) {
        return PostRoundFlow::NextIteration;
    }
    PostRoundFlow::Ran
}

/// The request this iteration sends, and the cache trace snapshot that goes with it.
struct BuiltRequest {
    request: rebon_api::CreateMessageRequest,
    request_cache_trace_context: Option<rebon_api::CacheTraceContext>,
}

/// 在首次 attachment poll 及压缩之后准备本次 provider 请求。
fn build_iteration_request(
    control: &TurnControlPlugin,
    fresh_history: bool,
    manager: &mut ContextManager,
    params: &mut QueryParams,
    context: &mut ToolContext,
    tx: &QueryEventSender,
    iteration: usize,
    cache_miss_reason: CacheMissReason,
) -> BuiltRequest {
    if iteration == 0 {
        let writeback = tx.dispatch_attachment_poll(
            AttachmentPollPhase::Eager,
            0,
            manager.messages(),
            params.attachment_poller.as_ref(),
        );
        let _ = apply_turn_hook_writeback(manager, params, context, tx, 0, writeback);
    }

    if let Some(notification) = code_mode::prepare(
        &control.engine,
        &control.session,
        params,
        context,
        manager.messages(),
        fresh_history,
    ) {
        let writeback = notification.dispatch(tx, manager.messages(), params, iteration);
        let _ = apply_turn_hook_writeback(manager, params, context, tx, iteration, writeback);
    }

    let request = build_model_request(&manager, &params);
    params.next_tool_choice = None;
    let request_cache_trace_context = request.cache_trace_context.clone();
    tx.emit_cache_trace(&CacheTraceEvent::RequestBuilt {
        request: &request,
        runtime_context_message: params.runtime_context_message.as_deref(),
        transient_context_message: params.transient_context_message.as_deref(),
        cache_miss_reason,
    });
    BuiltRequest {
        request,
        request_cache_trace_context,
    }
}

/// Initial provider-visible tool names used by dispatch enforcement.
fn initial_announced_tools(params: &QueryParams) -> std::collections::HashSet<String> {
    params
        .tools
        .iter()
        .map(|t| t.name.clone())
        .chain(
            std::iter::once(rebon_tool::RUN_WORKFLOW_ALIAS.to_string()).filter(|_| {
                params
                    .tools
                    .iter()
                    .any(|tool| tool.name == rebon_tool::WORKFLOW_TOOL_NAME)
            }),
        )
        .chain(std::iter::once(
            rebon_tool::STRUCTURED_OUTPUT_TOOL_NAME.to_string(),
        ))
        .collect()
}

/// Put this turn's transient context — the git status, worker-tool notes,
/// plugin sections, the teammate roster — into history once, right before
/// the turn's prompt, and only when it differs from the last copy history
/// holds (so an unchanged git status is not sent again, and one compacted
/// away counts as unsent).
///
/// Nothing is request-scoped, for any provider: context re-attached to every
/// request lands after the tool results mid-turn, and a model reads a user
/// message there as the user speaking again — it re-verifies and
/// re-summarises in answer. What changes inside a turn is mostly the model's
/// own work, which it already knows. When there is no prompt to put it
/// before (a continuation), it waits for the next turn.
fn prime_transient_context(params: &mut QueryParams) {
    let dynamic = params.attachment_poller.as_ref().and_then(|binding| {
        binding
            .poller
            .transient_context_for_query(&binding.session_id, &binding.turn_id)
    });
    params.transient_context_message =
        merge_transient_context(params.transient_context_message.take(), dynamic);
    materialize_durable_transient_context(
        &mut params.messages,
        &mut params.transient_context_message,
    );
    params.transient_context_message = None;
}

/// Commit hook history, attachment events, and context paths in order.
fn commit_turn_hook_writeback(
    manager: &mut ContextManager,
    context: &mut ToolContext,
    tx: &QueryEventSender,
    announce_iteration: usize,
    applied: TurnHookContext,
) {
    context.extend_coordinator_report_paths(applied.coordinator_report_paths);
    for message in applied.history {
        let user_message = (message.role == rebon_api::Role::User).then(|| message.clone());
        manager.push_message(message);
        if let Some(message) = user_message {
            let _ = tx.send(QueryEvent::TurnHookHistoryInjected {
                iteration: announce_iteration,
                message,
            });
        }
    }
    for attachment in applied.injected_attachments {
        let _ = tx.send(QueryEvent::AttachmentInjected {
            iteration: announce_iteration,
            message: attachment.clone(),
        });
        let model_message = model_message_for_attachment(&attachment);
        if !model_message.content.is_empty() {
            manager.push_message(model_message);
        }
    }
}

/// Apply parameter updates and commit one phase's writeback.
fn apply_turn_hook_writeback(
    manager: &mut ContextManager,
    params: &mut QueryParams,
    context: &mut ToolContext,
    tx: &QueryEventSender,
    announce_iteration: usize,
    writeback: TurnHookContext,
) -> Option<usize> {
    let applied = writeback.apply_to_params(params);
    let followups = applied.continue_followups;
    commit_turn_hook_writeback(manager, context, tx, announce_iteration, applied);
    followups
}

fn apply_turn_hook_writebacks(
    manager: &mut ContextManager,
    params: &mut QueryParams,
    context: &mut ToolContext,
    tx: &QueryEventSender,
    announce_iteration: usize,
) -> Option<usize> {
    apply_turn_hook_writeback(
        manager,
        params,
        context,
        tx,
        announce_iteration,
        tx.take_writeback(),
    )
}

impl TurnControlPlugin {
    async fn drive_once(&self) -> Option<Vec<ApiMessage>> {
        let engine = self.engine.clone();
        let session = self.session.clone();
        let mut params = self.params.clone();
        let fresh_history = code_mode::fresh_history(&params.messages);
        let mut context = self.context.clone();
        let cancel = self.cancel.clone();
        let tx = self.tx.clone();
        let _turn_guard = TurnGuard {
            session: session.clone(),
        };
        // Context reset restarts every subscriber's drive-local state.
        tx.begin_drive();
        let client = session.client_arc();

        if let Some(handle) = query_prune_handle(&params, &session) {
            handle.set_context_window_for_model(&params.model);
            if params.prune_level.is_none() {
                params.prune_level = Some(handle);
            }
        }

        let mut announced_tools = initial_announced_tools(&params);
        let mut total_usage = Usage::default();
        let mut last_message: Option<AssistantMessage> = None;
        let mut stop_reason_final: Option<StopReason> = None;
        let mut last_request_failure: Option<String> = None;
        // Overflow retry is shared by request-level and in-stream errors.
        let mut context_overflow_retried = false;
        // Count and back off transient replays until progress resets the streak.
        let mut transient_replay_streak: u32 = 0;
        // Break a compact loop when history cannot shrink further.
        let mut skip_auto_compact = false;
        // ContextManager is the sole live owner of query history.
        prime_transient_context(&mut params);
        let mut manager =
            ContextManager::new(params.system.clone(), std::mem::take(&mut params.messages));
        let mut pending_cache_miss_reason = CacheMissReason::None;
        let mut pending_max_token_content: Option<Vec<ApiContentBlock>> = None;
        let mut automatic_max_token_continuations = 0usize;
        let mut reasoning_cut_offs = ReasoningCutOffs::default();
        let mut truncated_tool_call_rounds = 0usize;
        let mut terminal = TerminalState::default();
        let mut iterations_run = 0usize;
        let hard_iteration_limit = params
            .max_iterations
            .saturating_add(crate::turn_hook::MAX_TERMINAL_CONTINUATION_ITERATIONS);

        'iteration: for iteration in 0..hard_iteration_limit {
            // Apply subscriber writebacks before building the next request.
            let _ =
                apply_turn_hook_writebacks(&mut manager, &mut params, &mut context, &tx, iteration);
            if iteration >= params.max_iterations {
                if terminal.continuations_remaining == 0 {
                    break;
                }
                terminal.continuations_remaining -= 1;
            }
            iterations_run = iteration + 1;
            if cancel.is_cancelled() {
                let _ = tx.send(QueryEvent::Cancelled);
                return None;
            }

            let (estimated_input_tokens, cache_miss_reason) = match compact_before_request(
                &mut manager,
                &mut params,
                &session,
                &tx,
                iteration,
                &mut skip_auto_compact,
                &mut pending_cache_miss_reason,
            )
            .await
            {
                PreTurnCompactFlow::Ran {
                    estimated_input_tokens,
                    cache_miss_reason,
                } => (estimated_input_tokens, cache_miss_reason),
                PreTurnCompactFlow::NextIteration => continue 'iteration,
            };

            let BuiltRequest {
                mut request,
                request_cache_trace_context,
            } = build_iteration_request(
                self,
                fresh_history,
                &mut manager,
                &mut params,
                &mut context,
                &tx,
                iteration,
                cache_miss_reason,
            );
            announced_tools.remove(RUN_CODE_TOOL);
            extend_announced_tools(&params, &mut announced_tools);
            if let Some(reasoning) = reasoning_cut_offs.pending.take() {
                request.thinking = Some(ThinkingConfig::Disabled);
                attach_cut_off_reasoning(&mut request.messages, &reasoning);
            }

            let accumulator = match open_and_drain_stream(
                &mut manager,
                &mut params,
                &session,
                &client,
                &cancel,
                &tx,
                request,
                &mut context_overflow_retried,
                &mut last_request_failure,
                &mut transient_replay_streak,
                &mut pending_cache_miss_reason,
            )
            .await
            {
                StreamDrainFlow::Ran { accumulator } => accumulator,
                StreamDrainFlow::NextIteration => continue 'iteration,
                StreamDrainFlow::Stop => return None,
            };

            let (message, wants_tools, truncated_tool_uses) = match settle_stream_outcome(
                &mut manager,
                &mut params,
                &mut context,
                &client,
                &tx,
                accumulator,
                iteration,
                &mut announced_tools,
                &mut total_usage,
                &mut stop_reason_final,
                &mut pending_max_token_content,
                &mut automatic_max_token_continuations,
                &mut reasoning_cut_offs,
                &mut truncated_tool_call_rounds,
                &mut transient_replay_streak,
                &request_cache_trace_context,
                &mut last_message,
            )
            .await
            {
                StreamOutcomeFlow::Ran {
                    message,
                    wants_tools,
                    truncated_tool_uses,
                } => (message, wants_tools, truncated_tool_uses),
                StreamOutcomeFlow::NextIteration => continue 'iteration,
                StreamOutcomeFlow::Stop => return None,
            };

            match settle_stop_reason(
                &mut manager,
                &mut params,
                &mut context,
                &client,
                &cancel,
                &tx,
                &message,
                iteration,
                wants_tools,
                &mut total_usage,
                &mut stop_reason_final,
                &mut terminal,
            )
            .await
            {
                StopReasonFlow::Ran => {}
                StopReasonFlow::NextIteration => continue 'iteration,
                StopReasonFlow::Stop => return None,
            }

            // The classifier sees history through the turn immediately before this
            // assistant response. The current response's narration is model-authored
            // and must not manufacture user intent for its own tool calls. A spawned
            // agent's user turns are its parent's words, not the user's.
            let user_turns = if context.agent_id().is_some() {
                crate::auto_mode_classifier::TranscriptUserTurns::DelegatingAgent
            } else {
                crate::auto_mode_classifier::TranscriptUserTurns::Human
            };
            let auto_mode_classifier_transcript =
                crate::auto_mode_classifier::serialize_auto_mode_transcript_as(
                    manager.messages(),
                    user_turns,
                );

            // Append the assistant message to history before dispatching
            // the tool calls, preserving QueryEngine behavior.
            manager.set_usage_baseline(message.usage.context_input_tokens());
            manager.push_message(ApiMessage {
                role: Role::Assistant,
                content: message.content.clone(),
            });

            let bookkeeping_tail = is_bookkeeping_tail(&message, &truncated_tool_uses);
            let (anchored_promoted, round_succeeded) = match run_tool_round(
                &engine,
                &mut manager,
                &mut params,
                &mut context,
                &cancel,
                &tx,
                &message,
                &mut announced_tools,
                &truncated_tool_uses,
                &auto_mode_classifier_transcript,
            )
            .await
            {
                ToolRoundFlow::Ran {
                    anchored_promoted,
                    all_succeeded,
                } => (anchored_promoted, all_succeeded),
                ToolRoundFlow::Cancelled => return None,
            };
            let history_after_round = manager.messages().len();

            match finish_tool_round(
                &mut manager,
                &mut params,
                &mut context,
                &session,
                &client,
                &tx,
                &message,
                iteration,
                wants_tools,
                anchored_promoted,
                estimated_input_tokens,
                &mut skip_auto_compact,
                &mut pending_cache_miss_reason,
            )
            .await
            {
                PostRoundFlow::Ran => {}
                PostRoundFlow::NextIteration => continue 'iteration,
                PostRoundFlow::Reset(reset_messages) => return Some(reset_messages),
            }

            // A final answer that also closed its tasks has nothing left for
            // the model to answer once those calls succeeded, unless the
            // round brought something new (an attachment, a hook's message).
            // It ends here, through the same waterfall as any final answer,
            // which can still keep the turn going.
            if bookkeeping_tail
                && round_succeeded
                && manager.messages().len() == history_after_round
            {
                let answer = bookkeeping_tail_answer(&message);
                stop_reason_final = answer.stop_reason.clone();
                match end_turn_or_continue(
                    &mut manager,
                    &mut params,
                    &mut context,
                    &client,
                    &tx,
                    &answer,
                    iteration,
                    &mut total_usage,
                    &mut stop_reason_final,
                    &mut terminal,
                )
                .await
                {
                    StopReasonFlow::Stop => return None,
                    StopReasonFlow::Ran | StopReasonFlow::NextIteration => continue 'iteration,
                }
            }

            let budget_writeback = tx.dispatch_turn_budget(iteration, params.max_iterations);
            // This phase historically joined history at this exact seam, before
            // queued raw-event hook writes are drained on the next iteration.
            let _ = apply_turn_hook_writeback(
                &mut manager,
                &mut params,
                &mut context,
                &tx,
                iteration + 1,
                budget_writeback,
            );
        }

        // Fell off the iteration cap without terminating.
        if let Some(err) = last_request_failure {
            let _ = tx.send(QueryEvent::Error(err));
        } else if let Some(message) = last_message {
            let _ = tx.send(QueryEvent::IterationLimitReached {
                iterations: iterations_run,
            });
            let _ = tx.send(QueryEvent::Done {
                final_message: message,
                stop_reason: stop_reason_final.unwrap_or(StopReason::EndTurn),
                total_usage,
            });
        } else {
            let _ = tx.send(QueryEvent::Error(
                "query loop exited without producing any assistant message".into(),
            ));
        }
        None
    }
}

pub(super) async fn dispatch_tool_use(
    engine: &Arc<Engine>,
    tool_use: &ToolUseBlock,
    context: &ToolContext,
    tx: &QueryEventSender,
    policy: PolicySources,
) -> Result<Value, ToolErrorPresentation> {
    let (child_context, mut progress_rx) = context.with_progress(tool_use.id.clone());
    let tool_name = tool_use.name.clone();
    let tool_use_id = tool_use.id.clone();
    let engine = Arc::clone(engine);
    let invoke_name = tool_use.name.clone();
    let mut invoke_input = tool_use.input.clone();
    match crate::hooks::run_pre_tool_use_hooks(
        &policy,
        &invoke_name,
        invoke_input.clone(),
        &tool_use_id,
    )
    .await
    {
        PreToolUseDecision::Continue { input } => {
            invoke_input = input;
        }
        PreToolUseDecision::Blocked { reason } => {
            return Err(ToolErrorPresentation::same("hook_blocked", reason));
        }
    }
    let policy_for_result = policy.clone();
    // The input the tool actually ran with, after `PreToolUse` rewrites: the
    // annotation phase reads the tool's path out of it, so it has to be the
    // dispatched one and not `tool_use.input`.
    let annotation_input = invoke_input.clone();
    let dispatched_input = invoke_input.clone();
    let invoke_tool_use_id = tool_use_id.clone();
    let invoke_context = child_context.clone();
    let mut invoke: BoxFuture<'static, Result<Value, ToolErrorPresentation>> = async move {
        let result = engine
            .invoke_tool(&invoke_name, invoke_input, &invoke_context)
            .await
            .map_err(|err: ToolError| err.presentation());
        match result {
            Ok(output) => Ok(crate::hooks::run_post_tool_use_hooks(
                &policy_for_result,
                &invoke_name,
                dispatched_input,
                output,
                &invoke_tool_use_id,
            )
            .await),
            Err(error) => {
                crate::hooks::run_post_tool_use_failure_hooks(
                    &policy_for_result,
                    &invoke_name,
                    dispatched_input,
                    &invoke_tool_use_id,
                    &error.model_message,
                )
                .await;
                Err(error)
            }
        }
    }
    .boxed();

    loop {
        tokio::select! {
            result = &mut invoke => {
                while let Ok(progress) = progress_rx.try_recv() {
                    let _ = tx.send(QueryEvent::ToolDispatchProgress {
                        tool_use_id: tool_use_id.clone(),
                        name: tool_name.clone(),
                        progress,
                    });
                }
                // Let subscribers add fields to a successful result before it
                // becomes the `ToolDispatchResult` event: the transcript and
                // the UI read the annotation off the same object the tool
                // returned, so annotating after the send would be invisible.
                let mut result = result;
                if let Ok(output) = result.as_mut() {
                    tx.annotate_tool_result(
                        &tool_name,
                        &annotation_input,
                        context.cwd(),
                        output,
                    );
                }
                return result;
            }
            Some(progress) = progress_rx.recv() => {
                let _ = tx.send(QueryEvent::ToolDispatchProgress {
                    tool_use_id: tool_use_id.clone(),
                    name: tool_name.clone(),
                    progress,
                });
            }
        }
    }
}
#[cfg(test)]
mod pre_turn_compact_tests {
    use super::*;
    use rebon_api::{ContentBlockStart, MockModelClient, PruneLevel};

    fn params_and_manager() -> (QueryParams, ContextManager) {
        let params = QueryParams {
            max_tokens: 128_000,
            prune_level: Some(PruneLevelHandle::with_context_window(
                PruneLevel::Conservative,
                128_000,
            )),
            ..QueryParams::new("mock", Vec::new())
        };
        let mut messages = vec![ApiMessage::user_text("x".repeat(300_000))];
        for _ in 0..5 {
            messages.push(ApiMessage::assistant_text("answer"));
            messages.push(ApiMessage::user_text("request"));
        }
        (params, ContextManager::new(None, messages))
    }

    /// A history well under both the auto-compact threshold and the hard
    /// guard, so only a cold-resume floor can make it compact.
    fn cold_resume_params_and_manager() -> (QueryParams, ContextManager) {
        let params = QueryParams {
            max_tokens: 8_000,
            prune_level: Some(PruneLevelHandle::with_context_window(
                PruneLevel::Conservative,
                200_000,
            )),
            ..QueryParams::new("mock", Vec::new())
        };
        let mut messages = vec![ApiMessage::user_text("x".repeat(80_000))];
        for _ in 0..5 {
            messages.push(ApiMessage::assistant_text("answer"));
            messages.push(ApiMessage::user_text("request"));
        }
        (params, ContextManager::new(None, messages))
    }

    /// Run one `compact_before_request` with the floor armed at
    /// `floor(estimate)`; returns how many model requests it made and the
    /// cache-miss reason it reported.
    async fn run_with_cold_resume_floor(
        iteration: usize,
        floor: impl FnOnce(u32) -> u32,
    ) -> (usize, CacheMissReason) {
        let (mut params, mut manager) = cold_resume_params_and_manager();
        let handle = params.prune_level.as_ref().unwrap();
        let estimate = next_request_input_estimate(&manager, &params);
        assert!(!handle.budget.should_auto_compact_for_tokens(estimate));
        let target = hard_context_guard_target(Some(handle), params.max_tokens).unwrap();
        assert!(estimate <= target);
        handle.budget.compact_once_if_at_least(floor(estimate));

        let mock = MockModelClient::new();
        mock.push_turn(vec![
            StreamEvent::ContentBlockStart {
                index: 0,
                content_block: ContentBlockStart::Text {
                    text: "summary of the idle session".into(),
                },
            },
            StreamEvent::ContentBlockStop { index: 0 },
            StreamEvent::MessageStop,
        ]);
        let session = SessionHandle::new(Arc::new(mock.clone()));
        let (raw_tx, _rx) = mpsc::unbounded_channel();
        let tx = QueryEventSender::new(raw_tx, &params.turn_hooks);
        let mut skip = false;
        let mut pending = CacheMissReason::None;
        let PreTurnCompactFlow::Ran {
            cache_miss_reason, ..
        } = compact_before_request(
            &mut manager,
            &mut params,
            &session,
            &tx,
            iteration,
            &mut skip,
            &mut pending,
        )
        .await
        else {
            panic!("pre-turn compaction must not restart the loop");
        };
        (mock.captured_requests().len(), cache_miss_reason)
    }

    #[tokio::test]
    async fn cold_resume_floor_below_history_compacts_first_request() {
        let (requests, reason) = run_with_cold_resume_floor(0, |estimate| estimate / 2).await;
        assert_eq!(requests, 1, "the summary request must run");
        assert_eq!(reason, CacheMissReason::CompactReplacedMessages);
    }

    #[tokio::test]
    async fn cold_resume_floor_above_history_does_not_compact() {
        let (requests, reason) = run_with_cold_resume_floor(0, |estimate| estimate + 1).await;
        assert_eq!(requests, 0);
        assert_eq!(reason, CacheMissReason::None);
    }

    #[tokio::test]
    async fn cold_resume_floor_is_ignored_after_the_first_request() {
        let (requests, _) = run_with_cold_resume_floor(1, |estimate| estimate / 2).await;
        assert_eq!(requests, 0);
    }

    #[tokio::test]
    async fn cold_resume_floor_respects_disabled_auto_compact_and_is_consumed() {
        let (mut params, mut manager) = cold_resume_params_and_manager();
        let handle = params.prune_level.clone().unwrap();
        handle.budget.set_auto_compact_enabled(false);
        handle.budget.compact_once_if_at_least(1);
        let mock = MockModelClient::new();
        let session = SessionHandle::new(Arc::new(mock.clone()));
        let (raw_tx, _rx) = mpsc::unbounded_channel();
        let tx = QueryEventSender::new(raw_tx, &params.turn_hooks);
        let mut skip = false;
        let mut pending = CacheMissReason::None;
        compact_before_request(
            &mut manager,
            &mut params,
            &session,
            &tx,
            0,
            &mut skip,
            &mut pending,
        )
        .await;
        assert!(mock.captured_requests().is_empty());
        assert_eq!(handle.budget.take_compact_once_if_at_least(), None);
    }

    #[tokio::test]
    async fn pre_turn_hard_guard_respects_disabled_cooldown_and_skip() {
        for gate in ["disabled", "cooldown", "skip"] {
            let (mut params, mut manager) = params_and_manager();
            let handle = params.prune_level.as_ref().unwrap();
            let mut skip = gate == "skip";
            if gate == "disabled" {
                handle.budget.set_auto_compact_enabled(false);
            }
            if gate == "cooldown" {
                for _ in 0..10 {
                    handle.budget.record_compact_failure();
                }
            }
            let target = hard_context_guard_target(Some(handle), params.max_tokens).unwrap();
            assert!(next_request_input_estimate(&manager, &params) > target);
            let mock = MockModelClient::new();
            let session = SessionHandle::new(Arc::new(mock.clone()));
            let (raw_tx, _rx) = mpsc::unbounded_channel();
            let tx = QueryEventSender::new(raw_tx, &params.turn_hooks);
            let mut pending = CacheMissReason::None;
            let result = compact_before_request(
                &mut manager,
                &mut params,
                &session,
                &tx,
                0,
                &mut skip,
                &mut pending,
            )
            .await;
            let PreTurnCompactFlow::Ran {
                estimated_input_tokens,
                cache_miss_reason,
            } = result
            else {
                panic!("pre-turn hard guard must not restart the loop");
            };
            assert!(mock.captured_requests().is_empty(), "{gate}");
            assert_eq!(
                cache_miss_reason,
                CacheMissReason::HardContextGuardTruncated
            );
            assert_eq!(
                estimated_input_tokens,
                next_request_input_estimate(&manager, &params)
            );
            assert!(estimated_input_tokens <= target);
        }
    }

    #[tokio::test]
    async fn pre_turn_hard_guard_recomputes_estimate_after_summary_in_any_iteration() {
        for iteration in [0, 1] {
            let (mut params, mut manager) = params_and_manager();
            let before = next_request_input_estimate(&manager, &params);
            let mock = MockModelClient::new();
            mock.push_turn(vec![
                StreamEvent::ContentBlockStart {
                    index: 0,
                    content_block: ContentBlockStart::Text {
                        text: "summary of old evidence".into(),
                    },
                },
                StreamEvent::ContentBlockStop { index: 0 },
                StreamEvent::MessageStop,
            ]);
            let session = SessionHandle::new(Arc::new(mock.clone()));
            let (raw_tx, _rx) = mpsc::unbounded_channel();
            let tx = QueryEventSender::new(raw_tx, &params.turn_hooks);
            let mut skip = false;
            let mut pending = CacheMissReason::None;
            let result = compact_before_request(
                &mut manager,
                &mut params,
                &session,
                &tx,
                iteration,
                &mut skip,
                &mut pending,
            )
            .await;
            let PreTurnCompactFlow::Ran {
                estimated_input_tokens,
                cache_miss_reason,
            } = result
            else {
                panic!("pre-turn summary must not restart the loop");
            };
            assert_eq!(mock.captured_requests().len(), 1);
            assert_eq!(cache_miss_reason, CacheMissReason::CompactReplacedMessages);
            assert_eq!(
                estimated_input_tokens,
                next_request_input_estimate(&manager, &params)
            );
            assert!(estimated_input_tokens < before);
            assert_eq!(
                params
                    .prune_level
                    .as_ref()
                    .unwrap()
                    .budget
                    .last_input_tokens(),
                estimated_input_tokens
            );
            assert!(!skip);
        }
    }

    #[tokio::test]
    async fn mid_turn_iteration_enforces_272k_cost_tier_cap_before_request() {
        let handle = PruneLevelHandle::with_model_context_limits(
            PruneLevel::Conservative,
            1_050_000,
            128_000,
            std::iter::empty::<(String, u32)>(),
            std::iter::empty::<(String, u32)>(),
        );
        handle.budget.set_model_cost_tier_tokens(Some(272_000));
        assert_eq!(handle.budget.auto_compact_threshold(), 244_800);
        assert_eq!(
            hard_context_guard_target(Some(&handle), 32_000),
            Some(258_400)
        );

        let mut params = QueryParams {
            max_tokens: 32_000,
            prune_level: Some(handle),
            ..QueryParams::new("gpt-6.3-astra", Vec::new())
        };
        // ~250k estimated tokens: above the 244.8k tier compact threshold,
        // below the 258.4k hard guard and well below the 1M window.
        let mut messages = vec![ApiMessage::user_text("x".repeat(1_000_000))];
        for _ in 0..5 {
            messages.push(ApiMessage::assistant_text("answer"));
            messages.push(ApiMessage::user_text("follow-up"));
        }
        let mut manager = ContextManager::new(None, messages);
        let before = next_request_input_estimate(&manager, &params);
        assert!(before >= 244_800 && before < 258_400, "before={before}");

        let mock = MockModelClient::new();
        mock.push_turn(vec![
            StreamEvent::ContentBlockStart {
                index: 0,
                content_block: ContentBlockStart::Text {
                    text: "compact summary under 272k".into(),
                },
            },
            StreamEvent::ContentBlockStop { index: 0 },
            StreamEvent::MessageStop,
        ]);
        let session = SessionHandle::new(Arc::new(mock.clone()));
        let (raw_tx, _rx) = mpsc::unbounded_channel();
        let tx = QueryEventSender::new(raw_tx, &params.turn_hooks);
        let mut skip = false;
        let mut pending = CacheMissReason::None;

        let result = compact_before_request(
            &mut manager,
            &mut params,
            &session,
            &tx,
            /* iteration */ 3,
            &mut skip,
            &mut pending,
        )
        .await;
        let PreTurnCompactFlow::Ran {
            estimated_input_tokens,
            cache_miss_reason,
        } = result
        else {
            panic!("mid-turn pre-request compact should continue current iteration");
        };
        assert_eq!(mock.captured_requests().len(), 1);
        assert_eq!(cache_miss_reason, CacheMissReason::CompactReplacedMessages);
        assert!(
            estimated_input_tokens < 244_800,
            "after compact={estimated_input_tokens}"
        );
    }
}

#[cfg(test)]
mod cancellation_tests {
    use super::*;
    use async_trait::async_trait;
    use futures_util::Stream;
    use rebon_api::{ModelError, ModelResult, StreamEventStream};
    use std::pin::Pin;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::task::{Context as TaskContext, Poll};
    use std::time::Duration;

    struct PendingProviderStream {
        polled: Arc<Notify>,
        dropped: Arc<AtomicBool>,
    }

    impl Stream for PendingProviderStream {
        type Item = ModelResult<StreamEvent>;

        fn poll_next(self: Pin<&mut Self>, _cx: &mut TaskContext<'_>) -> Poll<Option<Self::Item>> {
            self.polled.notify_one();
            Poll::Pending
        }
    }

    impl Drop for PendingProviderStream {
        fn drop(&mut self) {
            self.dropped.store(true, Ordering::Release);
        }
    }

    struct PendingProviderStreamClient {
        requests: Arc<AtomicUsize>,
        stream_polled: Arc<Notify>,
        stream_dropped: Arc<AtomicBool>,
    }

    #[async_trait]
    impl ModelClient for PendingProviderStreamClient {
        fn provider_name(&self) -> &'static str {
            "pending-provider-stream-test"
        }

        async fn create_message_stream(
            &self,
            _request: CreateMessageRequest,
        ) -> ModelResult<StreamEventStream> {
            self.requests.fetch_add(1, Ordering::AcqRel);
            Ok(Box::pin(PendingProviderStream {
                polled: self.stream_polled.clone(),
                dropped: self.stream_dropped.clone(),
            }))
        }
    }

    struct ControllerTransientClient {
        requests: Arc<AtomicUsize>,
    }

    #[async_trait]
    impl ModelClient for ControllerTransientClient {
        fn provider_name(&self) -> &'static str {
            "controller-transient-test"
        }

        async fn create_message_stream(
            &self,
            _request: CreateMessageRequest,
        ) -> ModelResult<StreamEventStream> {
            let request = self.requests.fetch_add(1, Ordering::AcqRel);
            assert_eq!(request, 0, "controller issued an unintended replay request");
            Err(ModelError::transient(
                "force TurnControlPlugin transient replay",
            ))
        }
    }

    async fn expect_cancelled(rx: &mut mpsc::UnboundedReceiver<QueryEvent>, boundary: &str) {
        tokio::time::timeout(Duration::from_secs(1), async {
            loop {
                match rx.recv().await {
                    Some(QueryEvent::Cancelled) => break,
                    Some(_) => {}
                    None => panic!("query ended without cancellation at {boundary}"),
                }
            }
        })
        .await
        .unwrap_or_else(|_| panic!("cancellation did not promptly interrupt {boundary}"));
    }

    #[tokio::test]
    async fn cancellation_drops_controller_owned_pending_provider_stream() {
        let requests = Arc::new(AtomicUsize::new(0));
        let stream_polled = Arc::new(Notify::new());
        let stream_dropped = Arc::new(AtomicBool::new(false));
        let client: Arc<dyn ModelClient> = Arc::new(PendingProviderStreamClient {
            requests: requests.clone(),
            stream_polled: stream_polled.clone(),
            stream_dropped: stream_dropped.clone(),
        });
        let cancel = CancelToken::new();
        let mut rx = run_query(
            Arc::new(Engine::new()),
            SessionHandle::new(client),
            QueryParams::new("mock", vec![ApiMessage::user_text("start")]),
            ToolContext::new(),
            cancel.clone(),
        );

        tokio::time::timeout(Duration::from_secs(1), stream_polled.notified())
            .await
            .expect("TurnControlPlugin did not poll the pending provider stream");
        assert_eq!(requests.load(Ordering::Acquire), 1);
        assert!(!stream_dropped.load(Ordering::Acquire));

        cancel.cancel();
        expect_cancelled(&mut rx, "the pending provider stream").await;

        assert_eq!(
            requests.load(Ordering::Acquire),
            1,
            "stream cancellation must not issue another request"
        );
        assert!(
            stream_dropped.load(Ordering::Acquire),
            "controller cancellation must drop the pending provider stream"
        );
    }

    #[tokio::test]
    async fn cancellation_interrupts_controller_transient_replay_backoff() {
        let requests = Arc::new(AtomicUsize::new(0));
        let client: Arc<dyn ModelClient> = Arc::new(ControllerTransientClient {
            requests: requests.clone(),
        });
        let session = SessionHandle::new(client);
        let params = QueryParams::new("mock", vec![ApiMessage::user_text("start")]);
        let cancel = CancelToken::new();
        let (raw_tx, mut rx) = mpsc::unbounded_channel();
        let tx = QueryEventSender::new(raw_tx, &params.turn_hooks);
        let plugin = TurnControlPlugin {
            engine: Arc::new(Engine::new()),
            session,
            params,
            context: ToolContext::new(),
            cancel: cancel.clone(),
            tx,
        };
        let backoff_entered = Arc::new(Notify::new());
        let probe = TransientReplayBackoffProbe {
            entered: backoff_entered.clone(),
            delay: Duration::from_secs(60),
        };
        let controller = tokio::spawn(
            TRANSIENT_REPLAY_BACKOFF_PROBE.scope(probe, async move { plugin.run().await }),
        );

        tokio::time::timeout(Duration::from_secs(1), backoff_entered.notified())
            .await
            .expect("TurnControlPlugin did not enter its transient replay backoff");
        assert_eq!(requests.load(Ordering::Acquire), 1);

        cancel.cancel();
        expect_cancelled(&mut rx, "TurnControlPlugin transient replay backoff").await;
        tokio::time::timeout(Duration::from_secs(1), controller)
            .await
            .expect("controller did not finish promptly after backoff cancellation")
            .expect("controller task panicked");

        assert_eq!(
            requests.load(Ordering::Acquire),
            1,
            "backoff cancellation must not replay the request"
        );
    }
}

#[cfg(test)]
mod retry_layer_tests {
    use super::*;
    use async_trait::async_trait;
    use rebon_api::{
        ContentBlockDelta, ContentBlockStart, MessageDeltaFields, ModelError, ModelResult,
        RetryConfig, RetryMiddleware, StreamEventStream,
    };
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn text_reply(text: &str) -> Vec<ModelResult<StreamEvent>> {
        vec![
            StreamEvent::MessageStart {
                message_id: "reply".into(),
                model: "mock".into(),
                usage: Default::default(),
            },
            StreamEvent::ContentBlockStart {
                index: 0,
                content_block: ContentBlockStart::Text {
                    text: String::new(),
                },
            },
            StreamEvent::ContentBlockDelta {
                index: 0,
                delta: ContentBlockDelta::TextDelta { text: text.into() },
            },
            StreamEvent::ContentBlockStop { index: 0 },
            StreamEvent::MessageDelta {
                delta: MessageDeltaFields {
                    stop_reason: Some(StopReason::EndTurn),
                    usage: Default::default(),
                },
            },
            StreamEvent::MessageStop,
        ]
        .into_iter()
        .map(Ok)
        .collect()
    }

    /// How each request fails, by its number; past the list it answers.
    #[derive(Clone, Copy)]
    enum Failure {
        /// The stream does not open.
        AtStart,
        /// The stream opens and fails before any visible output.
        MidStream,
        /// Every request fails to open.
        Always,
    }

    struct FlakyProvider {
        requests: Arc<AtomicUsize>,
        failures: Vec<Failure>,
    }

    #[async_trait]
    impl ModelClient for FlakyProvider {
        fn provider_name(&self) -> &'static str {
            "flaky-provider-test"
        }

        async fn create_message_stream(
            &self,
            _request: CreateMessageRequest,
        ) -> ModelResult<StreamEventStream> {
            let request = self.requests.fetch_add(1, Ordering::AcqRel);
            let failure = match self.failures.as_slice() {
                [Failure::Always] => Some(Failure::Always),
                failures => failures.get(request).copied(),
            };
            let events = match failure {
                Some(Failure::AtStart | Failure::Always) => {
                    return Err(ModelError::transient("connection reset"))
                }
                Some(Failure::MidStream) => vec![
                    Ok(StreamEvent::MessageStart {
                        message_id: "cut".into(),
                        model: "mock".into(),
                        usage: Default::default(),
                    }),
                    Err(ModelError::transient("stream reset")),
                ],
                None => text_reply("done"),
            };
            Ok(Box::pin(futures_util::stream::iter(events)))
        }
    }

    /// Run one query against `failures`, behind the retry middleware when
    /// `retried`, with no replay backoff. Returns the provider's request
    /// count and whether the turn ended with a reply.
    async fn run(failures: Vec<Failure>, retried: bool) -> (usize, bool) {
        let requests = Arc::new(AtomicUsize::new(0));
        let provider: Arc<dyn ModelClient> = Arc::new(FlakyProvider {
            requests: requests.clone(),
            failures,
        });
        let client: Arc<dyn ModelClient> = if retried {
            Arc::new(RetryMiddleware::wrap(provider, RetryConfig::for_tests()))
        } else {
            provider
        };
        let params = QueryParams::new("mock", vec![ApiMessage::user_text("start")]);
        let (raw_tx, mut rx) = mpsc::unbounded_channel();
        let tx = QueryEventSender::new(raw_tx, &params.turn_hooks);
        let plugin = TurnControlPlugin {
            engine: Arc::new(Engine::new()),
            session: SessionHandle::new(client),
            params,
            context: ToolContext::new(),
            cancel: CancelToken::new(),
            tx,
        };
        let probe = TransientReplayBackoffProbe {
            entered: Arc::new(Notify::new()),
            delay: std::time::Duration::ZERO,
        };
        TRANSIENT_REPLAY_BACKOFF_PROBE
            .scope(probe, async move { plugin.run().await })
            .await;
        let mut replied = false;
        while let Ok(event) = rx.try_recv() {
            replied |= matches!(event, QueryEvent::Done { .. });
        }
        (requests.load(Ordering::Acquire), replied)
    }

    /// A stream that never opens is retried by the middleware alone: the
    /// turn gives up after its attempts instead of replaying each of them
    /// another `MAX_TRANSIENT_REPLAYS` times.
    #[tokio::test]
    async fn a_stream_start_the_middleware_retried_is_not_replayed_again() {
        let attempts = RetryConfig::for_tests().max_retries as usize;
        assert_eq!(run(vec![Failure::Always], true).await, (attempts, false));
    }

    /// Without a retry layer the turn still replays a failed stream start.
    #[tokio::test]
    async fn a_stream_start_nobody_retried_is_still_replayed() {
        assert_eq!(run(vec![Failure::AtStart], false).await, (2, true));
    }

    /// A stream that fails after it opened is past every layer that could
    /// retry it, so the turn replays it with the middleware in place.
    #[tokio::test]
    async fn a_failure_after_the_stream_opened_is_still_replayed() {
        assert_eq!(run(vec![Failure::MidStream], true).await, (2, true));
    }
}

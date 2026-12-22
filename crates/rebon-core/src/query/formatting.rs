use super::*;

pub(super) fn channel_permission_broker_from(
    broker: &dyn PermissionBroker,
) -> Option<&crate::permission::ChannelPermissionBroker> {
    if let Some(cpb) = broker
        .as_any()
        .downcast_ref::<crate::permission::ChannelPermissionBroker>()
    {
        return Some(cpb);
    }
    if let Some(hooked_broker) = broker.as_any().downcast_ref::<HookedPermissionBroker>() {
        return channel_permission_broker_from(hooked_broker.inner().as_ref());
    }
    if let Some(rules_broker) = broker
        .as_any()
        .downcast_ref::<crate::policy::RulesBasedPermissionBroker>()
    {
        return channel_permission_broker_from(rules_broker.delegate().as_ref());
    }
    None
}

pub(super) fn truncate(s: &str, max: usize) -> String {
    if s.len() > max {
        let boundary = floor_char_boundary(s, max.saturating_sub(3));
        format!("{}...", &s[..boundary])
    } else {
        s.to_string()
    }
}

/// Name of the tool whose result shape `value` actually has.
///
/// `InvokeDeferredTool` runs the target tool and returns its result
/// verbatim, so a gateway call reports the gateway's name over the
/// target's payload. Left unresolved, every per-tool branch below misses
/// and the result falls through to raw JSON — a 20 K-char WebFetch page
/// comes back with every newline and quote escaped, roughly doubling its
/// tokens, and its paging hint is lost. The gateway input names the
/// target; unwrap it once here so a tool formats the same however it was
/// reached. Only deferred tools are reachable this way (WebFetch and
/// Workflow are the ones with a branch of their own); Read, Skill, Edit
/// and Write are eager and always arrive under their own name.
pub(super) fn effective_tool_name<'a>(tool_name: &'a str, input: Option<&'a Value>) -> &'a str {
    if tool_name != rebon_tool::INVOKE_DEFERRED_TOOL_NAME {
        return tool_name;
    }
    input
        .and_then(|input| input.get("tool_name"))
        .and_then(Value::as_str)
        .filter(|name| !name.is_empty())
        .unwrap_or(tool_name)
}

/// Convert a tool's raw JSON output into compact model-visible
/// `tool_result` content.
///
/// `input` is the tool call's arguments, used only to see through the
/// `InvokeDeferredTool` gateway; pass `None` where they aren't at hand.
///
/// `tools` is the turn's resolver, used only to ask the tool that produced
/// `value` whether it projects its own result
/// ([`rebon_tool::Tool::project_result_for_model`]). A tool whose result
/// needs a shape the engine cannot derive from JSON alone — an image block
/// beside a summary line — answers there instead of earning a branch here.
/// Pass `None` where no resolver is at hand; the generic projection below
/// then applies, as it does for every tool that declines.
///
/// Edit and Write send only a confirmation message — not the full file
/// content — back to the model, so they don't inflate the context window.  A 715 K-char
/// file edited five times would otherwise produce ~895 K tokens of
/// tool-result content in a single user message.
pub(super) fn compact_tool_result_for_model(
    tool_name: &str,
    input: Option<&Value>,
    value: &Value,
    tools: Option<&dyn rebon_tool::ToolResolver>,
) -> ToolResultContent {
    compact_tool_result_for_model_with_call_id(tool_name, None, input, value, tools)
}

/// Same as [`compact_tool_result_for_model`], and when `tool_use_id` is
/// provided (live tool execution rather than transcript replay), spills
/// truncated results to a temporary file so the model can inspect full content
/// on demand via `Read(offset, limit)` or `Grep`.
pub(super) fn compact_tool_result_for_model_with_call_id(
    tool_name: &str,
    tool_use_id: Option<&str>,
    input: Option<&Value>,
    value: &Value,
    tools: Option<&dyn rebon_tool::ToolResolver>,
) -> ToolResultContent {
    let effective = effective_tool_name(tool_name, input);
    let spill = tool_use_id.map(|id| (Some(id), effective));

    // Resolved under the *effective* name so a tool projects its own result
    // the same way whether the model called it directly or through the
    // `InvokeDeferredTool` gateway. No filter: the tool already ran, so the
    // question here is only which crate knows the shape of what came back.
    if let Some(resolver) = tools {
        let owner = match resolver.resolve(effective, None) {
            Ok(owner) => owner,
            Err(error) => {
                // Falling through to the generic projection is the safe answer
                // and the one this function gave before tools could project;
                // say so rather than losing the reason.
                tracing::debug!(
                    tool = tool_name,
                    %error,
                    "could not resolve the tool that produced this result; \
                     using the generic model projection"
                );
                None
            }
        };
        if let Some(content) = owner.and_then(|tool| tool.project_result_for_model(value)) {
            return content;
        }
    }
    match effective {
        "AskUserQuestion" => {
            ToolResultContent::text(format_ask_user_question_result_for_model(value))
        }
        "Skill" => {
            if let Some(prompt) = value.get("prompt").and_then(Value::as_str) {
                ToolResultContent::text(truncate_tool_result_content_with_spill(
                    prompt.to_string(),
                    spill,
                ))
            } else {
                let raw = serde_json::to_string(value).unwrap_or_default();
                ToolResultContent::text(truncate_tool_result_content_with_spill(raw, spill))
            }
        }
        "Workflow" | "RunWorkflow" => {
            // `workflowProgress` is render-only telemetry for the TUI workflow
            // card (the phase/agent/log tree). The model only needs the
            // result, status, and run metadata, so strip it before
            // serializing to keep the tool result compact.
            let value = match value.as_object() {
                Some(object) if object.contains_key("workflowProgress") => {
                    let mut object = object.clone();
                    object.remove("workflowProgress");
                    Value::Object(object)
                }
                _ => value.clone(),
            };
            let raw = serde_json::to_string(&value).unwrap_or_default();
            ToolResultContent::text(truncate_tool_result_content_with_spill(raw, spill))
        }
        "Read" => read_tool_result_for_model(value, true),
        "WebFetch" => ToolResultContent::text(truncate_tool_result_content_with_spill(
            format_web_fetch_result_for_model(value),
            spill,
        )),
        "Edit" | "FileEditTool" => {
            let path = value
                .get("filePath")
                .and_then(Value::as_str)
                .unwrap_or("<unknown>");
            let replacements = value
                .get("replacements")
                .and_then(Value::as_u64)
                .unwrap_or(1);
            if replacements > 1 {
                ToolResultContent::text(format!(
                    "The file {path} has been updated. \
                     All {replacements} occurrences were successfully replaced."
                ))
            } else {
                ToolResultContent::text(format!("The file {path} has been updated successfully."))
            }
        }
        "MultiEdit" => {
            // The raw result carries `content` and `originalFile` (both whole
            // files) plus every edit's strings for the diff renderer; echoing
            // them would park two copies of the file in the context for the
            // rest of the session.
            let path = value
                .get("filePath")
                .and_then(Value::as_str)
                .unwrap_or("<unknown>");
            let edits = value.get("editCount").and_then(Value::as_u64).unwrap_or(1);
            let replacements = value
                .get("replacements")
                .and_then(Value::as_u64)
                .unwrap_or(edits);
            ToolResultContent::text(format!(
                "The file {path} has been updated successfully. \
                 Applied {edits} edit(s), {replacements} replacement(s)."
            ))
        }
        "Write" | "FileWriteTool" => {
            let path = value
                .get("filePath")
                .and_then(Value::as_str)
                .unwrap_or("<unknown>");
            let num_lines = value.get("numLines").and_then(Value::as_u64);
            let write_type = value.get("type").and_then(Value::as_str).unwrap_or("write");
            match (write_type, num_lines) {
                ("create", Some(n)) => ToolResultContent::text(format!(
                    "The file {path} has been created successfully. ({n} lines)"
                )),
                ("create", None) => ToolResultContent::text(format!(
                    "The file {path} has been created successfully."
                )),
                (_, Some(n)) => ToolResultContent::text(format!(
                    "The file {path} has been written successfully. ({n} lines)"
                )),
                (_, None) => ToolResultContent::text(format!(
                    "The file {path} has been written successfully."
                )),
            }
        }
        _ => {
            let raw = serde_json::to_string(value).unwrap_or_default();
            ToolResultContent::text(truncate_tool_result_content_with_spill(raw, spill))
        }
    }
}

/// WebFetch results carry the page text in `content`; hand it to the
/// model as plain text with a compact header — JSON-escaping a 20 K-char
/// page would inflate every newline and quote into escape sequences.
fn format_web_fetch_result_for_model(value: &Value) -> String {
    let Some(content) = value.get("content").and_then(Value::as_str) else {
        return serde_json::to_string(value).unwrap_or_default();
    };
    let mut header = Vec::new();
    if let Some(title) = value.get("title").and_then(Value::as_str) {
        header.push(format!("Title: {title}"));
    }
    let url = value
        .get("final_url")
        .or_else(|| value.get("url"))
        .and_then(Value::as_str)
        .unwrap_or("<unknown>");
    let status = value.get("status").and_then(Value::as_u64).unwrap_or(0);
    header.push(format!("URL: {url} (HTTP {status})"));
    if let Some(note) = value.get("note").and_then(Value::as_str) {
        header.push(format!("Note: {note}"));
    }
    let mut text = format!("{}\n\n{content}", header.join("\n"));
    if let Some(next_offset) = value.get("next_offset").and_then(Value::as_u64) {
        let total = value
            .get("total_chars")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        text.push_str(&format!(
            "\n\n[Truncated at char {next_offset} of {total} — call WebFetch again with offset={next_offset} to continue.]"
        ));
    }
    text
}

pub(super) fn read_tool_result_for_model(value: &Value, include_binary: bool) -> ToolResultContent {
    match value.get("type").and_then(Value::as_str) {
        Some("batch") => {
            let Some(results) = value.get("results").and_then(Value::as_array) else {
                return ToolResultContent::text(truncate_tool_result_content(value.to_string()));
            };
            const SUMMARY_BUDGET: usize = rebon_tool::read::READ_BATCH_NOTICE_BUDGET;
            let delivery = rebon_tool::read::read_batch_delivery(results, include_binary);
            let mut blocks = Vec::new();
            let mut text_bytes = 0usize;
            let mut omitted = Vec::new();
            let mut partially_returned = false;
            for (index, result) in results.iter().enumerate() {
                let path = result
                    .get("filePath")
                    .and_then(Value::as_str)
                    .or_else(|| {
                        result
                            .get("file")
                            .and_then(|file| file.get("filePath"))
                            .and_then(Value::as_str)
                    })
                    .unwrap_or("<unknown>");
                if delivery[index] == rebon_tool::read::ReadBatchDelivery::Omitted {
                    omitted.push((index + 1, path));
                    continue;
                }
                let mut item = vec![ToolResultContentBlock::Text(TextBlock {
                    text: format!("File: {path}"),
                })];
                match read_tool_result_for_model(result, include_binary) {
                    ToolResultContent::Text(text) => {
                        item.push(ToolResultContentBlock::Text(TextBlock { text }))
                    }
                    ToolResultContent::Blocks(content) => item.extend(content),
                }
                if delivery[index] == rebon_tool::read::ReadBatchDelivery::Partial {
                    for block in item {
                        if let ToolResultContentBlock::Text(mut text) = block {
                            let remaining = (rebon_tool::read::READ_BATCH_TEXT_BUDGET
                                - SUMMARY_BUDGET)
                                .saturating_sub(text_bytes);
                            if text.text.len() > remaining {
                                let boundary = floor_char_boundary(&text.text, remaining);
                                text.text.truncate(boundary);
                            }
                            text_bytes += text.text.len();
                            blocks.push(ToolResultContentBlock::Text(text));
                        }
                    }
                    partially_returned = true;
                    omitted.push((index + 1, path));
                } else {
                    blocks.extend(item);
                }
            }
            if !omitted.is_empty() {
                let mut notice = format!("[{} Read result(s) partially returned or omitted due to the batch output budget. Retry these targets separately, with fewer PDF pages when needed:", omitted.len());
                let mut listed = 0;
                for (index, path) in &omitted {
                    let status = if listed == 0 && partially_returned {
                        " (partially returned)"
                    } else {
                        " (omitted)"
                    };
                    let display_path = if path.len() > 160 {
                        let start = floor_char_boundary(path, 78);
                        let mut end = path.len() - 79;
                        while !path.is_char_boundary(end) {
                            end += 1;
                        }
                        format!("{}...{}", &path[..start], &path[end..])
                    } else {
                        path.to_string()
                    };
                    let entry = format!("\n  result {index}: {display_path}{status}");
                    if notice.len() + entry.len() + 128 > SUMMARY_BUDGET {
                        break;
                    }
                    notice.push_str(&entry);
                    listed += 1;
                }
                if listed < omitted.len() {
                    notice.push_str(&format!("\n  and {} further results, starting at result {}; consult the original targets.", omitted.len() - listed, omitted[listed].0));
                }
                notice.push(']');
                blocks.push(ToolResultContentBlock::Text(TextBlock { text: notice }));
            }
            ToolResultContent::blocks(blocks)
        }
        Some("image") => read_image_tool_result_for_model(value),
        Some("pdf") => read_pdf_tool_result_for_model(value, include_binary),
        Some("parts") => read_pdf_parts_tool_result_for_model(value, include_binary),
        _ => {
            let raw = serde_json::to_string(value).unwrap_or_default();
            ToolResultContent::text(truncate_read_prefix(raw))
        }
    }
}

/// Keep sequential `Read` text outputs prefix-oriented up to Read's own 32 KB
/// budget instead of middle-truncating them at [`MAX_TOOL_RESULT_CHARS`].
fn truncate_read_prefix(s: String) -> String {
    let cap = rebon_tool::read::READ_BATCH_TEXT_BUDGET;
    if s.len() <= cap {
        return s;
    }
    let boundary = floor_char_boundary(&s, cap);
    let truncated = &s[..boundary];
    format!(
        "{truncated}\n\n[... truncated — read result was {} bytes, \
         capped at {cap}; use Read(offset, limit) for remaining sections]",
        s.len()
    )
}

pub(super) fn read_image_tool_result_for_model(value: &Value) -> ToolResultContent {
    let Some(file) = value.get("file").and_then(Value::as_object) else {
        let raw = serde_json::to_string(value).unwrap_or_default();
        return ToolResultContent::text(truncate_tool_result_content(raw));
    };
    let media_type = file
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or("image/png");
    let Some(data) = file.get("base64").and_then(Value::as_str) else {
        let raw = serde_json::to_string(value).unwrap_or_default();
        return ToolResultContent::text(truncate_tool_result_content(raw));
    };

    ToolResultContent::blocks(vec![ToolResultContentBlock::Image(ImageBlock::base64(
        media_type, data,
    ))])
}

pub(super) fn read_pdf_tool_result_for_model(
    value: &Value,
    include_binary: bool,
) -> ToolResultContent {
    let Some(file) = value.get("file").and_then(Value::as_object) else {
        let raw = serde_json::to_string(value).unwrap_or_default();
        return ToolResultContent::text(truncate_tool_result_content(raw));
    };
    let Some(data) = file.get("base64").and_then(Value::as_str) else {
        let raw = serde_json::to_string(value).unwrap_or_default();
        return ToolResultContent::text(truncate_tool_result_content(raw));
    };
    let file_path = file
        .get("filePath")
        .and_then(Value::as_str)
        .unwrap_or("<unknown>");
    let size = file
        .get("originalSize")
        .and_then(Value::as_u64)
        .unwrap_or(0);

    let summary = ToolResultContentBlock::Text(TextBlock {
        text: format!("PDF file read: {file_path} ({})", format_bytes(size)),
    });
    if !include_binary {
        return ToolResultContent::blocks(vec![summary]);
    }

    ToolResultContent::blocks(vec![
        summary,
        ToolResultContentBlock::Document(DocumentBlock::base64("application/pdf", data)),
    ])
}

pub(super) fn read_pdf_parts_tool_result_for_model(
    value: &Value,
    include_binary: bool,
) -> ToolResultContent {
    let Some(file) = value.get("file").and_then(Value::as_object) else {
        let raw = serde_json::to_string(value).unwrap_or_default();
        return ToolResultContent::text(truncate_tool_result_content(raw));
    };
    let file_path = file
        .get("filePath")
        .and_then(Value::as_str)
        .unwrap_or("<unknown>");
    let size = file
        .get("originalSize")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let count = file.get("count").and_then(Value::as_u64).unwrap_or(0);
    let mut blocks = vec![ToolResultContentBlock::Text(TextBlock {
        text: format!(
            "PDF pages extracted: {count} page(s) from {file_path} ({})",
            format_bytes(size)
        ),
    })];
    if !include_binary {
        return ToolResultContent::blocks(blocks);
    }

    if let Some(pages) = file.get("pages").and_then(Value::as_array) {
        for page in pages {
            let media_type = page
                .get("type")
                .and_then(Value::as_str)
                .unwrap_or("image/jpeg");
            if let Some(data) = page.get("base64").and_then(Value::as_str) {
                blocks.push(ToolResultContentBlock::Image(ImageBlock::base64(
                    media_type, data,
                )));
            }
        }
    }

    ToolResultContent::blocks(blocks)
}

pub(super) fn format_bytes(bytes: u64) -> String {
    if bytes >= 1024 * 1024 {
        format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
    } else if bytes >= 1024 {
        format!("{:.0} KB", bytes as f64 / 1024.0)
    } else {
        format!("{bytes} bytes")
    }
}
pub(super) fn format_ask_user_question_result_for_model(value: &Value) -> String {
    // 历史 transcript 可能保留异步占位记录，必须保留原文，不能伪装成用户答案。
    if let Some(pending) = crate::deferred_question::pending_model_text(value) {
        return pending.to_string();
    }
    let answers_text = value
        .get("answers")
        .and_then(Value::as_object)
        .map(|answers| {
            answers
                .iter()
                .map(|(question_text, answer)| {
                    let answer = answer
                        .as_str()
                        .map(str::to_string)
                        .unwrap_or_else(|| answer.to_string());
                    let annotation = value
                        .get("annotations")
                        .and_then(Value::as_object)
                        .and_then(|annotations| annotations.get(question_text));

                    let mut parts = vec![format!("\"{question_text}\"=\"{answer}\"")];
                    if let Some(preview) = annotation
                        .and_then(|annotation| annotation.get("preview"))
                        .and_then(Value::as_str)
                        .filter(|preview| !preview.is_empty())
                    {
                        parts.push(format!("selected preview:\n{preview}"));
                    }
                    if let Some(notes) = annotation
                        .and_then(|annotation| annotation.get("notes"))
                        .and_then(Value::as_str)
                        .filter(|notes| !notes.is_empty())
                    {
                        parts.push(format!("user notes: {notes}"));
                    }
                    parts.join(" ")
                })
                .collect::<Vec<_>>()
                .join(", ")
        })
        .unwrap_or_default();

    format!(
        "User has answered your questions: {answers_text}. You can now continue with the user's \
         answers in mind."
    )
}

pub(crate) fn format_ask_user_question_answer_for_transcript(value: &Value) -> Option<String> {
    let answers = value.get("answers").and_then(Value::as_object)?;
    if answers.is_empty() {
        return None;
    }

    let annotations = value.get("annotations").and_then(Value::as_object);
    let mut ordered_questions = Vec::new();
    if let Some(questions) = value.get("questions").and_then(Value::as_array) {
        for question in questions {
            let Some(question_text) = question
                .get("question")
                .and_then(Value::as_str)
                .filter(|text| !text.trim().is_empty())
            else {
                continue;
            };
            if answers.contains_key(question_text)
                && !ordered_questions
                    .iter()
                    .any(|existing: &String| existing.as_str() == question_text)
            {
                ordered_questions.push(question_text.to_string());
            }
        }
    }

    let mut remaining = answers
        .keys()
        .filter(|question| {
            !ordered_questions
                .iter()
                .any(|existing| existing == *question)
        })
        .cloned()
        .collect::<Vec<_>>();
    remaining.sort();
    ordered_questions.extend(remaining);

    let mut lines = vec!["Answered questions:".to_string()];
    for question_text in ordered_questions {
        let Some(answer) = answers.get(&question_text) else {
            continue;
        };
        let answer = answer
            .as_str()
            .map(str::to_string)
            .unwrap_or_else(|| answer.to_string());
        lines.push(format!("- {question_text}"));
        lines.push(format!("  Answer: {answer}"));

        let annotation = annotations.and_then(|annotations| annotations.get(&question_text));
        if let Some(preview) = annotation
            .and_then(|annotation| annotation.get("preview"))
            .and_then(Value::as_str)
            .filter(|preview| !preview.trim().is_empty())
        {
            lines.push("  Selected preview:".to_string());
            lines.extend(preview.lines().map(|line| format!("    {line}")));
        }
        if let Some(notes) = annotation
            .and_then(|annotation| annotation.get("notes"))
            .and_then(Value::as_str)
            .filter(|notes| !notes.trim().is_empty())
        {
            lines.push(format!("  Notes: {notes}"));
        }
    }

    Some(lines.join("\n"))
}

pub(super) fn append_permission_extra_text_to_tool_result(
    content: &mut ToolResultContent,
    extra_text: Option<&str>,
) {
    let Some(extra_text) = extra_text.map(str::trim).filter(|text| !text.is_empty()) else {
        return;
    };

    let note = format!("User note after approving this tool call: {extra_text}");
    match content {
        ToolResultContent::Text(text) => {
            if text.is_empty() {
                *text = note;
            } else {
                text.push_str("\n\n");
                text.push_str(&note);
            }
        }
        ToolResultContent::Blocks(blocks) => {
            blocks.push(ToolResultContentBlock::Text(TextBlock { text: note }));
        }
    }
}

/// Hard cap on generic tool-result content written into conversation history.
/// Keeping each entry bounded at write time (24 KB ≈ 6 K tokens) prevents
/// oversized tool dumps from bloating an append-only prompt cache, while
/// live executions spill the full output to disk so the model can pull
/// specific sections on demand with `Read(offset, limit)` or `Grep`.
pub(super) const MAX_TOOL_RESULT_CHARS: usize = 24_000;

/// Truncate a tool-result string to [`MAX_TOOL_RESULT_CHARS`] with
/// deterministic head+tail preservation and an inline truncation note
/// (without writing to disk, e.g. during transcript replay).
pub(super) fn truncate_tool_result_content(s: String) -> String {
    truncate_tool_result_content_with_spill(s, None)
}

/// Truncate a tool-result string to [`MAX_TOOL_RESULT_CHARS`] keeping head and
/// tail slices on UTF-8 boundaries. When `spill` is `Some((call_id, label))`
/// and truncation occurs, writes the full untruncated content to a temporary
/// file and points the model to it so omitted lines stay readable on demand.
pub(super) fn truncate_tool_result_content_with_spill(
    s: String,
    spill: Option<(Option<&str>, &str)>,
) -> String {
    if s.len() <= MAX_TOOL_RESULT_CHARS {
        return s;
    }
    let head_budget = MAX_TOOL_RESULT_CHARS / 2;
    let tail_budget = MAX_TOOL_RESULT_CHARS - head_budget;
    let head_end = floor_char_boundary(&s, head_budget);
    let mut tail_start = s.len().saturating_sub(tail_budget);
    while tail_start < s.len() && !s.is_char_boundary(tail_start) {
        tail_start += 1;
    }
    if tail_start < head_end {
        tail_start = head_end;
    }

    let head = &s[..head_end];
    let tail = &s[tail_start..];
    let omitted_chars = s[head_end..tail_start].chars().count();
    let total_lines = s.lines().count();
    let spilled_path = spill.and_then(|(call_id, label)| {
        rebon_tools_core::tool_output_spill::spill_tool_output(call_id, label, &s)
    });

    match spilled_path {
        Some(path) => format!(
            "{head}\n\n[Output truncated: {omitted_chars} chars omitted ({total_lines} lines, {} bytes total). Full output saved to {}. Use Read(offset, limit) or Grep to inspect specific sections.]\n\n{tail}",
            s.len(),
            path.display(),
        ),
        None => format!(
            "{head}\n\n[... truncated {omitted_chars} chars — tool result was {} bytes ({total_lines} lines), capped at {MAX_TOOL_RESULT_CHARS} to fit context window ...]\n\n{tail}",
            s.len(),
        ),
    }
}

/// Find the largest byte index <= `max` that is a valid char boundary.
/// Equivalent to `str::floor_char_boundary` (nightly-only).
pub(super) fn floor_char_boundary(s: &str, max: usize) -> usize {
    if max >= s.len() {
        return s.len();
    }
    let mut i = max;
    while i > 0 && !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}

pub(super) fn input_str<'a>(
    input: &'a serde_json::Map<String, Value>,
    key: &str,
) -> Option<&'a str> {
    input.get(key).and_then(Value::as_str)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// A file a batch Read left out of the model's view was not seen, so
    /// Write may not replace it. Once it is seen, a later change on disk
    /// does not take that back, and Edit never needed the Read.
    #[tokio::test]
    async fn omitted_batch_read_does_not_count_as_seen_for_write() {
        use rebon_tool::{Tool, ToolContext};

        let dir = tempfile::tempdir().unwrap();
        let cache = rebon_tools_core::file_state::FileStateCache::new();
        let ctx = ToolContext::new().with_file_state_cache(cache.clone());
        let mut paths = Vec::new();
        for i in 0..10 {
            let path = dir.path().join(format!("file-{i}.txt"));
            let content = format!("marker-{i} {}\n", "x".repeat(95)).repeat(300);
            std::fs::write(&path, content).unwrap();
            paths.push(path);
        }
        let targets: Vec<_> = paths.iter().map(|path| json!({"path":path})).collect();
        let result = rebon_tool::ReadTool
            .call(json!({"targets": targets}), &ctx)
            .await
            .unwrap();
        let projected = read_tool_result_for_model(&result, true).to_plain_text();
        assert!(projected.len() <= 32 * 1024, "{}", projected.len());
        assert!(projected.contains("marker-0"));
        assert!(!projected.contains("marker-9"));
        assert!(cache.get(&paths[0]).is_some());
        assert!(cache.get(&paths[9]).is_none());
        let error = rebon_tool::WriteTool
            .call(json!({"file_path":paths[9],"content":"replacement"}), &ctx)
            .await
            .unwrap_err();
        assert!(error.to_string().contains("has not been read"), "{error}");
        assert!(std::fs::read_to_string(&paths[9])
            .unwrap()
            .starts_with("marker-9"));

        let reread = rebon_tool::ReadTool
            .call(json!({"targets": [{"path": paths[9]}]}), &ctx)
            .await
            .unwrap();
        assert!(read_tool_result_for_model(&reread, true)
            .to_plain_text()
            .contains("marker-9"));
        let previous = cache.get(&paths[9]).unwrap();
        std::fs::write(&paths[9], "external change").unwrap();
        let targets: Vec<_> = paths.iter().map(|path| json!({"path":path})).collect();
        let result = rebon_tool::ReadTool
            .call(json!({"targets": targets}), &ctx)
            .await
            .unwrap();
        assert!(!read_tool_result_for_model(&result, true)
            .to_plain_text()
            .contains("external change"));
        // The omitted re-read leaves the earlier observation in place.
        assert_eq!(cache.get(&paths[9]).unwrap().content, previous.content);

        // Edit matches the current content; no fresh Read is needed.
        rebon_tool::EditTool
            .call(
                json!({"file_path":paths[9],"old_string":"external change","new_string":"edited"}),
                &ctx,
            )
            .await
            .unwrap();
        assert_eq!(std::fs::read_to_string(&paths[9]).unwrap(), "edited");

        // The batch showed file 0 only up to its byte budget: part of it, so
        // a Write needs a full Read or `overwrite`.
        let error = rebon_tool::WriteTool
            .call(json!({"file_path":paths[0],"content":"replacement"}), &ctx)
            .await
            .unwrap_err();
        assert!(error.to_string().contains("only part of it"), "{error}");
        rebon_tool::WriteTool
            .call(
                json!({"file_path":paths[0],"content":"replacement","overwrite":true}),
                &ctx,
            )
            .await
            .unwrap();
        assert_eq!(std::fs::read_to_string(&paths[0]).unwrap(), "replacement");
    }

    #[test]
    fn batch_read_enforces_combined_text_budget_and_names_omitted_results() {
        let results: Vec<_> = (0..10)
            .map(|i| json!({"type":"text", "file":{"filePath":format!("/file-{i}"), "content":"中".repeat(5000)}}))
            .collect();
        let value = json!({"type":"batch", "results":results});
        for include_binary in [true, false] {
            let content = read_tool_result_for_model(&value, include_binary);
            let text = content.to_plain_text();
            assert!(text.len() <= 32 * 1024, "{}", text.len());
            assert!(text.contains("/file-0"));
            assert!(text.contains("/file-9"), "omitted path must be identified");
            assert!(text.contains("omitted"), "omission must be explicit");
        }
    }

    #[test]
    fn small_batch_read_returns_every_target() {
        let results: Vec<_> = (0..16)
            .map(|i| json!({"type":"text", "file":{"filePath":format!("/file-{i}"), "content":format!("content-{i}")}}))
            .collect();
        let text = read_tool_result_for_model(&json!({"type":"batch", "results":results}), true)
            .to_plain_text();
        for i in 0..16 {
            assert!(text.contains(&format!("content-{i}\"")));
        }
        assert!(!text.contains("omitted"));
    }

    #[test]
    fn batch_read_notice_lists_all_results_for_maximum_batch() {
        let results: Vec<_> = (0..32)
            .map(|i| json!({"type":"text", "file":{"filePath":format!("/file-{i}/{}", "x".repeat(300)), "content":"x".repeat(100_000)}}))
            .collect();
        let text = read_tool_result_for_model(&json!({"type":"batch", "results":results}), true)
            .to_plain_text();
        assert!(
            text.len() <= rebon_tool::read::READ_BATCH_TEXT_BUDGET,
            "{}",
            text.len()
        );
        for i in 1..=32 {
            assert!(
                text.contains(&format!("result {i}: /file-{}", i - 1)),
                "missing result {i}"
            );
        }
        assert!(!text.contains("further results"));
    }

    #[test]
    fn oversized_single_text_result_keeps_its_content_prefix() {
        let value = json!({"type":"batch", "results":[
            {"type":"text", "file":{"filePath":"/big", "content":format!("requested-line-500 {}", "x".repeat(120_000))}}
        ]});
        let text = read_tool_result_for_model(&value, true).to_plain_text();
        assert!(text.len() <= 32 * 1024);
        assert!(text.contains("requested-line-500"));
        assert!(text.contains("/big") && text.contains("partially returned"));
    }

    #[test]
    fn batch_read_caps_binary_and_identifies_later_targets() {
        let image = "x".repeat(15 * 1024 * 1024);
        let value = json!({"type":"batch", "results":[
            {"type":"image", "file":{"filePath":"/first.png", "type":"image/png", "base64":image}},
            {"type":"image", "file":{"filePath":"/second.png", "type":"image/png", "base64":image}},
            {"type":"text", "file":{"filePath":"/later", "content":"later"}}
        ]});
        let content = read_tool_result_for_model(&value, true);
        let ToolResultContent::Blocks(blocks) = &content else {
            panic!("expected blocks")
        };
        assert_eq!(
            blocks
                .iter()
                .filter(|block| matches!(block, ToolResultContentBlock::Image(_)))
                .count(),
            1
        );
        let text = content.to_plain_text();
        assert!(
            text.contains("/second.png") && text.contains("/later") && text.contains("omitted")
        );
    }

    #[test]
    fn batch_read_projects_each_multimodal_result_and_error() {
        let value = json!({"type":"batch","results":[
            {"type":"text","file":{"filePath":"/a","content":"hello"}},
            {"type":"image","file":{"filePath":"/b","type":"image/png","base64":"img"}},
            {"type":"pdf","file":{"filePath":"/c","originalSize":3,"base64":"pdf"}},
            {"type":"parts","file":{"filePath":"/d","count":1,"pages":[{"base64":"page"}]}},
            {"type":"error","filePath":"/e","error":"denied"}
        ]});
        let ToolResultContent::Blocks(blocks) = read_tool_result_for_model(&value, true) else {
            panic!("expected blocks")
        };
        assert_eq!(
            blocks
                .iter()
                .filter(|b| matches!(b, ToolResultContentBlock::Image(_)))
                .count(),
            2
        );
        assert_eq!(
            blocks
                .iter()
                .filter(|b| matches!(b, ToolResultContentBlock::Document(_)))
                .count(),
            1
        );
        let text = serde_json::to_string(&blocks).unwrap();
        for expected in ["/a", "/b", "/c", "/d", "/e", "hello", "denied"] {
            assert!(text.contains(expected), "missing {expected}");
        }
    }

    /// A tool with no projection of its own falls through to the generic
    /// path, whatever its result carries. The `ComputerUse` shape stands in
    /// for "a result the engine has no branch for": without its owning
    /// plugin's [`rebon_tool::Tool::project_result_for_model`] it is raw
    /// JSON, which is what makes the plugin-side override load-bearing.
    #[test]
    fn a_result_no_tool_projects_falls_through_to_raw_json() {
        let value = json!({
            "type": "computer_use",
            "action": "click",
            "status": "active",
            "screenshot": {
                "base64": "cG5n",
                "mediaType": "image/png",
                "width": 800,
                "height": 600,
                "scale": 2
            }
        });

        let content = compact_tool_result_for_model("ComputerUse", None, &value, None);
        let text = content.as_text().expect("no branch means raw JSON text");
        assert!(text.contains("\"action\":\"click\""), "{text}");
    }

    #[test]
    fn truncate_handles_multibyte_char_at_cut_boundary() {
        let text = "watcher  0.9.13 主要是更新了百科的头像高亮问题还有微型大炮遗物的伤害适配问题，更新后 description 就只保留最近的四次更新说明，现在有七条了太多了";

        let truncated = truncate(text, 50);

        assert!(truncated.ends_with("..."), "{truncated}");
        assert!(truncated.len() <= 50, "{truncated}");
    }

    #[test]
    fn truncate_keeps_short_multibyte_text_unchanged() {
        let text = "主要是更新";

        assert_eq!(truncate(text, 50), text);
    }

    #[test]
    fn workflow_model_result_strips_render_only_progress() {
        // `workflowProgress` is render-only telemetry for the TUI; it must
        // not leak into the model-facing tool result (which already carries
        // the script `result`).
        let value = json!({
            "status": "completed",
            "runId": "wf_demo",
            "agentCount": 3,
            "result": { "child": "done" },
            "workflowProgress": {
                "runId": "wf_demo",
                "workflowName": "demo",
                "entries": [
                    { "sequence": 1, "entry": { "type": "agent", "label": "finder" } }
                ],
            },
        });

        let content = compact_tool_result_for_model("Workflow", None, &value, None);
        let text = content.as_text().expect("workflow result is text");
        assert!(
            !text.contains("workflowProgress"),
            "model result must not contain render-only progress: {text}"
        );
        // The substantive fields the model needs are preserved.
        assert!(text.contains("\"status\":\"completed\""), "{text}");
        assert!(text.contains("\"result\""), "{text}");
        assert!(text.contains("wf_demo"), "{text}");
    }

    #[test]
    fn gateway_calls_compact_like_the_tool_they_invoke() {
        let page = json!({
            "url": "https://docs.rs/tokio",
            "status": 200,
            "title": "tokio - Rust",
            "content": "# tokio\n\nAn \"async\" runtime.\n",
            "offset": 0,
            "total_chars": 40_000,
            "truncated": true,
            "next_offset": 20_000,
        });

        let direct = compact_tool_result_for_model("WebFetch", None, &page, None)
            .as_text()
            .expect("web fetch result is text")
            .to_string();
        let gateway = compact_tool_result_for_model(
            "InvokeDeferredTool",
            Some(&json!({"tool_name": "WebFetch", "arguments": {"url": "https://docs.rs/tokio"}})),
            &page,
            None,
        )
        .as_text()
        .expect("web fetch result is text")
        .to_string();

        assert_eq!(gateway, direct);
        assert!(gateway.contains("Title: tokio - Rust"), "{gateway}");
        // Plain text, not a JSON blob with every newline escaped, and the
        // paging hint survives.
        assert!(gateway.contains("An \"async\" runtime."), "{gateway}");
        assert!(gateway.contains("offset=20000"), "{gateway}");

        // A gateway call whose input is unavailable still formats as
        // before rather than losing the result.
        let blind = compact_tool_result_for_model("InvokeDeferredTool", None, &page, None)
            .as_text()
            .expect("fallback result is text")
            .to_string();
        assert!(blind.starts_with('{'), "{blind}");
    }

    #[test]
    fn multi_edit_result_is_a_confirmation_not_the_file() {
        let whole_file = "fn main() {}\n".repeat(2_000);
        let value = json!({
            "type": "update",
            "filePath": "src/main.rs",
            "oldString": "a",
            "newString": "b",
            "editCount": 3,
            "replacements": 4,
            "edits": [{ "old_string": "a", "new_string": "b", "replace_all": true, "replacements": 2 }],
            "content": whole_file,
            "originalFile": whole_file,
        });

        let content = compact_tool_result_for_model("MultiEdit", None, &value, None);
        let text = content.as_text().expect("multi edit result is text");
        assert_eq!(
            text,
            "The file src/main.rs has been updated successfully. \
             Applied 3 edit(s), 4 replacement(s)."
        );
    }

    #[test]
    fn workflow_model_result_without_progress_is_unchanged() {
        let value = json!({ "status": "completed", "result": { "child": "done" } });
        let content = compact_tool_result_for_model("Workflow", None, &value, None);
        let text = content.as_text().expect("workflow result is text");
        assert!(text.contains("\"status\":\"completed\""), "{text}");
        assert!(text.contains("done"), "{text}");
    }

    #[test]
    fn oversized_generic_tool_result_keeps_head_tail_and_spills_full_output() {
        let body = format!(
            "HEAD_SENTINEL\n{}\nTAIL_SENTINEL",
            (0..1500)
                .map(|i| format!("middle line {i:04} payload"))
                .collect::<Vec<_>>()
                .join("\n")
        );
        let value = json!({ "output": body });
        let expected_raw = serde_json::to_string(&value).unwrap();
        assert!(expected_raw.len() > MAX_TOOL_RESULT_CHARS);

        let content = compact_tool_result_for_model_with_call_id(
            "CustomTool",
            Some("call_generic_spill"),
            None,
            &value,
            None,
        );
        let text = content.as_text().expect("generic result is text");
        assert!(text.contains("HEAD_SENTINEL"), "head lost");
        assert!(text.contains("TAIL_SENTINEL"), "tail lost");
        assert!(
            text.contains("Use Read(offset, limit) or Grep to inspect specific sections."),
            "{text}"
        );
        assert!(text.len() < MAX_TOOL_RESULT_CHARS + 512, "{}", text.len());

        let marker = "Full output saved to ";
        let start = text.find(marker).expect("spilled path marker missing") + marker.len();
        let rest = &text[start..];
        let end = rest
            .find(". Use Read(offset, limit)")
            .expect("path terminator missing");
        let spilled_path = std::path::PathBuf::from(&rest[..end]);
        assert!(
            rebon_tools_core::tool_output_spill::is_spilled_tool_output_path(&spilled_path),
            "spilled path outside tool-outputs dir: {}",
            spilled_path.display()
        );
        assert_eq!(
            std::fs::read_to_string(&spilled_path).unwrap(),
            expected_raw
        );
        let _ = std::fs::remove_file(&spilled_path);
    }

    #[test]
    fn replay_truncation_preserves_head_tail_without_spilling_to_disk() {
        let content = format!("START-{}-END", "中".repeat(15_000));
        let truncated = truncate_tool_result_content(content);
        assert!(truncated.starts_with("START-"));
        assert!(truncated.ends_with("-END"));
        assert!(!truncated.contains("Full output saved to"));
        assert!(truncated.contains("truncated"));
    }
}

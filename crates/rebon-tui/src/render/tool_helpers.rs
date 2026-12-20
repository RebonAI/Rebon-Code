use super::*;
use rebon_message_tui::widget_subtree::{line_content, wrap_terminal_text};

#[allow(dead_code)]
pub(super) fn tool_status_label(status: ToolCallStatus) -> &'static str {
    match status {
        ToolCallStatus::Pending => "pending",
        ToolCallStatus::InProgress => "running",
        ToolCallStatus::Completed => "completed",
        ToolCallStatus::Failed => "failed",
    }
}

pub(super) fn hyperlink_path_label(path: &str, label: String, supports_hyperlinks: bool) -> String {
    if supports_hyperlinks {
        if let Some(url) = super::file_url::file_path_url(Path::new(path)) {
            return rebon_shell::create_hyperlink(&url, Some(&label), true);
        }
    }
    label
}

pub(super) fn location_label(location: &ToolCallLocation, supports_hyperlinks: bool) -> String {
    let label = match location.line {
        Some(line) => format!("{}:{line}", location.path),
        None => location.path.clone(),
    };
    hyperlink_path_label(&location.path, label, supports_hyperlinks)
}

pub(super) fn generated_image_saved_line(path: &str, supports_hyperlinks: bool) -> String {
    hyperlink_path_label(path, format!("Saved to: {path}"), supports_hyperlinks)
}

pub(super) fn is_image_generation_tool(name: &str) -> bool {
    matches!(name, "ImageGeneration" | "image_generation")
}

/// 先去掉 OSC-8，再用可见文本的字节偏移标注完整链接。BEL 与 ST 都是合法结束符。
fn parse_osc8(text: &str, mut link: impl FnMut(usize, usize, &str)) -> String {
    let mut visible = String::with_capacity(text.len());
    let mut active = None;
    let mut rest = text;
    while let Some((before, sequence)) = rest.split_once("\x1b]8;") {
        visible.push_str(before);
        let Some((end, len)) = sequence
            .match_indices(['\x07', '\x1b'])
            .find_map(|(i, ch)| {
                if ch == "\x07" {
                    Some((i, 1))
                } else if sequence[i..].starts_with("\x1b\\") {
                    Some((i, 2))
                } else {
                    None
                }
            })
        else {
            // 未结束的控制序列不能把残缺的目标地址漏到屏幕上。
            return visible;
        };
        rest = &sequence[end + len..];
        let Some((_, target)) = sequence[..end].split_once(';') else {
            active = None;
            continue;
        };
        if target.is_empty() {
            if let Some((start, url)) = active.take() {
                link(start, visible.len(), url);
            }
        } else {
            active = Some((visible.len(), target));
        }
    }
    visible.push_str(rest);
    visible
}

pub(super) fn wrap_height_visible(text: &str, width: u16) -> u16 {
    if text.contains("\x1b]8;") {
        wrap_height(&parse_osc8(text, |_, _, _| {}), width)
    } else {
        wrap_height(text, width)
    }
}

pub(super) fn apply_line_hyperlinks(lines: &[Line<'_>], area: Rect, buf: &mut Buffer) {
    if area.is_empty()
        || !lines
            .iter()
            .flat_map(|l| &l.spans)
            .any(|span| span.content.contains("\x1b]8;"))
    {
        return;
    }

    let mut links = Vec::new();
    let plain = lines
        .iter()
        .enumerate()
        .map(|(line, source)| {
            let visible = parse_osc8(&line_content(source), |start_byte, end_byte, target| {
                links.push(rebon_message_tui::HyperlinkRange {
                    line,
                    start_byte,
                    end_byte,
                    target: target.to_owned(),
                });
            });
            let mut plain = Line::raw(visible);
            plain.alignment = source.alignment;
            plain
        })
        .collect::<Vec<_>>();
    paint_hyperlinks(&plain, &links, area, buf);
}

pub(super) fn apply_markdown_hyperlink_layers(
    layers: &[rebon_message_tui::HyperlinkPaintLayer],
    buf: &mut Buffer,
) {
    for layer in layers {
        paint_hyperlinks(&layer.text.lines, &layer.hyperlinks, layer.area, buf);
    }
}

/// 工具卡和 Markdown 都按原矩形重新排一次带索引的遮罩。长链接换行时，
/// 只在真正画出字素的格子上附加控制序列，不改宽字符的后续占位格。
fn paint_hyperlinks(
    lines: &[Line<'_>],
    links: &[rebon_message_tui::HyperlinkRange],
    area: Rect,
    buf: &mut Buffer,
) {
    use ratatui::buffer::{CellDiffOption, CellWidth};
    use std::num::NonZeroU16;

    if area.is_empty() || links.is_empty() {
        return;
    }
    let mut links = links
        .iter()
        .filter_map(|link| terminal_hyperlink_target(&link.target).map(|target| (link, target)))
        .collect::<Vec<_>>();
    links.sort_unstable_by_key(|(link, _)| (link.line, link.start_byte));

    // Indexed 色只存在于遮罩，单次排版最多标记 256 个不同的链接。
    for batch in links.chunks(256) {
        let mut remaining = batch.iter().enumerate().peekable();
        let masked_lines = lines
            .iter()
            .enumerate()
            .map(|(row, line)| {
                let text = line_content(line);
                let mut spans = Vec::new();
                let mut offset = 0;
                while let Some((index, (link, _))) =
                    remaining.next_if(|(_, (link, _))| link.line == row)
                {
                    let Some(label) = text.get(link.start_byte..link.end_byte) else {
                        continue;
                    };
                    if label.is_empty() || link.start_byte < offset {
                        continue;
                    }
                    if offset < link.start_byte {
                        spans.push(Span::raw(text[offset..link.start_byte].to_owned()));
                    }
                    spans.push(Span::styled(
                        label.to_owned(),
                        Style::new().fg(Color::Indexed(index as u8)),
                    ));
                    offset = link.end_byte;
                }
                if offset < text.len() {
                    spans.push(Span::raw(text[offset..].to_owned()));
                }
                let mut masked = Line::from(spans);
                masked.alignment = line.alignment;
                masked
            })
            .collect::<Vec<_>>();
        let mut mask = Buffer::empty(area);
        let wrapped = wrap_terminal_text(masked_lines.into(), area.width);
        Paragraph::new(wrapped).render(area, &mut mask);

        for (i, mark) in mask.content.iter().enumerate() {
            let Color::Indexed(index) = mark.fg else {
                continue;
            };
            let Some(cell) = buf.cell_mut(mask.pos_of(i)) else {
                continue;
            };
            if cell.symbol() != mark.symbol() || cell.symbol().chars().any(char::is_control) {
                continue;
            }
            let Some(width) = NonZeroU16::new(cell.cell_width()) else {
                continue;
            };
            let target = &batch[usize::from(index)].1;
            // 每格独立闭合，局部重绘或只变更 URL 时也不会把链接延伸到相邻字符。
            let linked = rebon_shell::create_hyperlink(target, Some(cell.symbol()), true);
            cell.set_symbol(&linked)
                .set_diff_option(CellDiffOption::ForcedWidth(width));
        }
    }
}

fn terminal_hyperlink_target(target: &str) -> Option<String> {
    // 每个可点击字素都要附带一次 URL，限制异常长的目标，仍显示原标签。
    if target.is_empty() || target.len() > 4096 || target.chars().any(char::is_control) {
        return None;
    }
    if !target.chars().any(char::is_whitespace)
        && (target
            .get(..8)
            .is_some_and(|p| p.eq_ignore_ascii_case("https://"))
            || target
                .get(..7)
                .is_some_and(|p| p.eq_ignore_ascii_case("http://")))
    {
        let url = url::Url::parse(target).ok()?;
        return url.has_host().then(|| target.to_owned());
    }
    let url = if target
        .get(..5)
        .is_some_and(|p| p.eq_ignore_ascii_case("file:"))
    {
        if target.chars().any(char::is_whitespace) {
            return None;
        }
        url::Url::parse(target).ok()?
    } else {
        url::Url::from_file_path(target).ok()?
    };
    // 显式文件 URL 和由本地绝对路径转换的 URL 都要排除远程共享。
    if url
        .host_str()
        .is_some_and(|host| !host.eq_ignore_ascii_case("localhost"))
        || url.query().is_some()
        || url.fragment().is_some()
        || url.to_file_path().is_err()
    {
        return None;
    }
    Some(url.to_string())
}

pub(super) fn strip_osc8_from_lines(lines: &[Line<'static>]) -> Vec<Line<'static>> {
    let mut plain = lines.to_vec();
    for span in plain.iter_mut().flat_map(|line| &mut line.spans) {
        if span.content.contains("\x1b]8;") {
            span.content = parse_osc8(&span.content, |_, _, _| {}).into();
        }
    }
    plain
}

// Compact JSON value formatting moved to the shared `rebon-render` so
// the GPUI app formats tool params identically. Re-exported so every
// `super::compact_json_value` / `super::is_default_json_value` call site (via
// `mod.rs use tool_helpers::*`) keeps resolving unchanged.
pub(super) use rebon_render::json_compact::{compact_json_value, is_default_json_value};

pub(super) fn is_agent_final_output(
    tool_name: &str,
    raw_output: Option<&HashMap<String, Value>>,
) -> bool {
    tool_name == "Agent"
        && raw_output
            .map(|output| output.contains_key("final_text") || output.contains_key("usage"))
            .unwrap_or(false)
}

pub(super) fn agent_map_string<'a>(
    map: Option<&'a HashMap<String, Value>>,
    keys: &[&str],
) -> Option<&'a str> {
    let map = map?;
    keys.iter()
        .find_map(|key| map.get(*key).and_then(Value::as_str))
}

pub(super) fn is_plan_agent_final_output(
    tool: &crate::streaming::StreamingToolUse,
    raw_output: Option<&HashMap<String, Value>>,
) -> bool {
    if !is_agent_final_output(&tool.tool_name, raw_output) {
        return false;
    }

    [raw_output, tool.raw_input.as_ref()]
        .into_iter()
        .any(|map| {
            agent_map_string(
                map,
                &["agent_type", "agentType", "subagent_type", "subagentType"],
            )
            .is_some_and(|agent_type| agent_type.eq_ignore_ascii_case("Plan"))
        })
}

pub(super) fn raw_agent_read_file_count(raw_output: &HashMap<String, Value>) -> Option<u64> {
    raw_output
        .get("read_file_count")
        .or_else(|| raw_output.get("readFileCount"))
        .or_else(|| raw_output.get("read_files"))
        .and_then(Value::as_u64)
}

pub(super) fn agent_final_history_read_count(raw_output: &HashMap<String, Value>) -> Option<u64> {
    raw_output
        .get("sub_agent_tool_calls")
        .or_else(|| raw_output.get("subAgentToolCalls"))
        .and_then(Value::as_array)
        .map(|calls| {
            calls
                .iter()
                .filter(|call| {
                    let ok = call.get("ok").and_then(Value::as_bool).unwrap_or(true);
                    let is_read = call
                        .get("name")
                        .and_then(Value::as_str)
                        .is_some_and(|name| matches!(name, "Read" | "FileReadTool"));
                    ok && is_read
                })
                .count() as u64
        })
}

fn agent_usage_token_counts(raw_output: &HashMap<String, Value>) -> Option<(u64, u64, u64)> {
    let usage = raw_output.get("usage").and_then(Value::as_object)?;
    let token_count = |keys: &[&str]| {
        keys.iter()
            .find_map(|key| usage.get(*key).and_then(Value::as_u64))
    };
    let input_tokens = token_count(&["input_tokens", "inputTokens"]);
    let cache_read_tokens = token_count(&["cache_read_input_tokens", "cacheReadInputTokens"]);
    let prompt_cache_hit_tokens = token_count(&["prompt_cache_hit_tokens", "promptCacheHitTokens"]);
    let cumulative_output_tokens =
        token_count(&["cumulative_output_tokens", "cumulativeOutputTokens"]);
    let direct_output_tokens = token_count(&["output_tokens", "outputTokens"]);
    let output_tokens = cumulative_output_tokens
        .filter(|tokens| *tokens > 0)
        .or(direct_output_tokens)
        .or(cumulative_output_tokens);

    if input_tokens.is_none()
        && cache_read_tokens.is_none()
        && prompt_cache_hit_tokens.is_none()
        && output_tokens.is_none()
    {
        return None;
    }

    Some((
        input_tokens.unwrap_or(0),
        cache_read_tokens
            .unwrap_or(0)
            .max(prompt_cache_hit_tokens.unwrap_or(0)),
        output_tokens.unwrap_or(0),
    ))
}

pub(super) fn agent_usage_header_summary(raw_output: &HashMap<String, Value>) -> Option<String> {
    let (input_tokens, cached_tokens, output_tokens) = agent_usage_token_counts(raw_output)?;
    Some(format!(
        "Input {input_tokens} tokens, Cached {cached_tokens} tokens, Output {output_tokens} tokens"
    ))
}

pub(super) fn agent_final_summary_line(raw_output: &HashMap<String, Value>) -> String {
    let read_files = agent_final_history_read_count(raw_output)
        .or_else(|| raw_agent_read_file_count(raw_output))
        .unwrap_or(0);
    let (input_tokens, cached_tokens, output_tokens) =
        agent_usage_token_counts(raw_output).unwrap_or_default();
    format!(
        "Read {read_files} files, Input {input_tokens} tokens, Cached {cached_tokens} tokens, Output {output_tokens} tokens"
    )
}

pub(super) fn agent_final_text_lines(raw_output: &HashMap<String, Value>) -> Vec<String> {
    raw_output
        .get("final_text")
        .and_then(Value::as_str)
        .map(|text| text.lines().map(str::to_string).collect::<Vec<_>>())
        .filter(|lines| lines.iter().any(|line| !line.trim().is_empty()))
        .unwrap_or_else(|| vec![agent_final_summary_line(raw_output)])
}

#[cfg(test)]
mod hyperlink_target_tests {
    use super::terminal_hyperlink_target;

    #[test]
    fn local_file_targets_are_safe_and_encoded() {
        let path = std::env::current_dir().unwrap().join("recording #1.mp4");
        let target = terminal_hyperlink_target(path.to_str().unwrap()).unwrap();
        assert!(target.starts_with("file:"));
        assert!(target.contains("%20%23"));
        assert_eq!(terminal_hyperlink_target(&target), Some(target.clone()));
    }

    #[test]
    fn unsafe_or_relative_targets_are_rejected() {
        for target in [
            "javascript:alert(1)",
            "relative/video.mp4",
            "file://remote/video.mp4",
            "file:///video.mp4#fragment",
            "file:///video\u{1b}x",
            "https://host/a b",
            "https://",
            "https://host/\u{7}a",
            "https://host/\u{1b}]52;c;bad",
            r"\\server\share\remote.txt",
        ] {
            assert_eq!(terminal_hyperlink_target(target), None, "{target:?}");
        }
    }
}

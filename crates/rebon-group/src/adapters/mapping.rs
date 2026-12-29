//! Declarative template rendering and multi-format response parsing for
//! external Memory and Mailbox adapters (MCP & HTTP).

use std::collections::HashMap;

use serde_json::{Map, Value};

use super::{
    MailboxAdapterConfig, MailboxChannel, MailboxMessage, MemoryAdapterConfig, MemoryItem,
    MemoryKind, MemoryScope,
};

/// Renders a JSON argument template by replacing exact placeholders
/// (`"{{limit}}"` -> typed JSON value, dropping keys whose value is `Null`)
/// and inline placeholders (`"[{{channel}}] {{text}}"` -> interpolated string).
pub fn render_template(template: &Value, vars: &HashMap<&str, Value>) -> Value {
    match template {
        Value::String(raw) => render_string_value(raw, vars),
        Value::Array(items) => Value::Array(
            items
                .iter()
                .map(|item| render_template(item, vars))
                .filter(|item| !item.is_null())
                .collect(),
        ),
        Value::Object(map) => {
            let mut out = Map::new();
            for (key, value) in map {
                let rendered = render_template(value, vars);
                if !rendered.is_null() {
                    out.insert(key.clone(), rendered);
                }
            }
            Value::Object(out)
        }
        other => other.clone(),
    }
}

fn render_string_value(raw: &str, vars: &HashMap<&str, Value>) -> Value {
    if let Some(key) = raw
        .strip_prefix("{{")
        .and_then(|rest| rest.strip_suffix("}}"))
    {
        if !key.contains("{{") && !key.contains("}}") {
            return vars.get(key.trim()).cloned().unwrap_or(Value::Null);
        }
    }
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(start) = rest.find("{{") {
        out.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        let Some(end) = after.find("}}") else {
            out.push_str(&rest[start..]);
            rest = "";
            break;
        };
        let key = after[..end].trim();
        if let Some(value) = vars.get(key) {
            if !value.is_null() {
                out.push_str(&scalar_to_string(value));
            }
        }
        rest = &after[end + 2..];
    }
    out.push_str(rest);
    Value::String(out)
}

fn scalar_to_string(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Array(items) => items
            .iter()
            .map(scalar_to_string)
            .collect::<Vec<_>>()
            .join(","),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

/// Extracts plain text when an MCP tool returns `{ content: [{ type: "text", text }] }`.
pub fn extract_mcp_text(value: &Value) -> Option<String> {
    if let Some(text) = value.as_str() {
        return Some(text.to_string());
    }
    let content = value.get("content")?.as_array()?;
    let parts: Vec<&str> = content
        .iter()
        .filter_map(|block| block.get("text").and_then(Value::as_str))
        .collect();
    if parts.is_empty() {
        None
    } else {
        Some(parts.join("\n"))
    }
}

/// Parses a MemoryAdapter search/list payload from JSON, MCP text-wrapped JSON,
/// or Magpie formatted memory lines.
pub fn parse_memory_response(raw: &Value, config: &MemoryAdapterConfig) -> Vec<MemoryItem> {
    if let Some(text) = extract_mcp_text(raw) {
        if let Ok(parsed_json) = serde_json::from_str::<Value>(text.trim()) {
            let items = parse_memory_json(&parsed_json, config);
            if !items.is_empty() {
                return items;
            }
        }
        return parse_memory_text(&text, config);
    }
    parse_memory_json(raw, config)
}

fn parse_memory_json(value: &Value, config: &MemoryAdapterConfig) -> Vec<MemoryItem> {
    let array = extract_array(
        value,
        config.mapping.items_field.as_deref(),
        &[
            "items", "memories", "results", "entities", "nodes", "notes", "data",
        ],
    );
    let Some(array) = array else {
        return Vec::new();
    };
    array
        .iter()
        .enumerate()
        .filter_map(|(idx, item)| memory_item_from_json(item, idx, config))
        .collect()
}

fn memory_item_from_json(
    item: &Value,
    idx: usize,
    config: &MemoryAdapterConfig,
) -> Option<MemoryItem> {
    if let Some(text) = item.as_str() {
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return None;
        }
        return Some(MemoryItem {
            id: format!("{}-{}", config.id, idx + 1),
            adapter_id: config.id.clone(),
            scope: MemoryScope::Project,
            kind: MemoryKind::Fact,
            text: trimmed.to_string(),
            read_only: config.read_only,
            ..Default::default()
        });
    }
    let obj = item.as_object()?;
    let text = first_str(
        obj,
        &["text", "memory", "content", "fact", "body", "summary"],
    )
    .map(str::to_string)
    .or_else(|| {
        // Knowledge graph entity shape: { name, entityType, observations: [...] }.
        let observations = obj.get("observations")?.as_array()?;
        let joined: Vec<&str> = observations.iter().filter_map(Value::as_str).collect();
        if joined.is_empty() {
            None
        } else {
            let prefix = first_str(obj, &["name", "title"]).unwrap_or_default();
            if prefix.is_empty() {
                Some(joined.join("; "))
            } else {
                Some(format!("{prefix}: {}", joined.join("; ")))
            }
        }
    })?;
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return None;
    }
    let id = first_str(obj, &["id", "memory_id", "name", "key", "identifier"])
        .map(str::to_string)
        .unwrap_or_else(|| format!("{}-{}", config.id, idx + 1));
    let scope = first_str(obj, &["scope", "namespace"])
        .map(MemoryScope::parse)
        .unwrap_or(MemoryScope::Project);
    let kind = first_str(obj, &["kind", "entityType", "category", "type"])
        .map(MemoryKind::parse)
        .unwrap_or(MemoryKind::Fact);
    let tags = obj
        .get("tags")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(|tag| tag.trim_start_matches('#').to_string())
                .filter(|tag| !tag.is_empty())
                .collect()
        })
        .unwrap_or_default();
    Some(MemoryItem {
        id,
        adapter_id: config.id.clone(),
        scope,
        kind,
        text: trimmed.to_string(),
        tags,
        why: first_str(obj, &["why", "reason"]).map(str::to_string),
        author: first_str(obj, &["author", "from", "agent"]).map(str::to_string),
        project: first_str(obj, &["project", "repo"]).map(str::to_string),
        source_path: first_str(obj, &["path", "source_path", "file"]).map(str::to_string),
        updated_at_ms: obj
            .get("updatedAtMs")
            .or_else(|| obj.get("updated_at_ms"))
            .and_then(Value::as_u64)
            .unwrap_or(0),
        read_only: config.read_only,
    })
}

/// Parses Magpie-style formatted lines:
/// `[m_0e0aa3d4849a] fact, this project (...), #tag1 #tag2, 2026-12-25T14:19+08:00: Body (why: ...)`
pub fn parse_memory_text(text: &str, config: &MemoryAdapterConfig) -> Vec<MemoryItem> {
    let mut items = Vec::new();
    for (idx, raw_line) in text.lines().enumerate() {
        let line = raw_line.trim();
        if line.is_empty()
            || line.starts_with("(looked in:")
            || line.starts_with("Nothing remembered")
        {
            continue;
        }
        if let Some(parsed) = parse_magpie_memory_line(line, config) {
            items.push(parsed);
            continue;
        }
        if line.starts_with("- ") || line.starts_with("* ") {
            let body = line[2..].trim();
            if !body.is_empty() {
                items.push(MemoryItem {
                    id: format!("{}-line-{}", config.id, idx + 1),
                    adapter_id: config.id.clone(),
                    scope: MemoryScope::Project,
                    kind: MemoryKind::Fact,
                    text: body.to_string(),
                    read_only: config.read_only,
                    ..Default::default()
                });
            }
        }
    }
    items
}

fn parse_magpie_memory_line(line: &str, config: &MemoryAdapterConfig) -> Option<MemoryItem> {
    let rest = line.strip_prefix('[')?;
    let close = rest.find(']')?;
    let id = rest[..close].trim();
    if id.is_empty() {
        return None;
    }
    let after_id = rest[close + 1..].trim();
    // Split metadata header from body on the timestamp colon `...T14:19+08:00: <body...>`,
    // falling back to the first `: ` separator.
    let (meta, body_raw) = split_header_and_body(after_id)?;
    let (text, why) = split_trailing_why(body_raw.trim());
    let mut kind = MemoryKind::Fact;
    let mut scope = MemoryScope::Project;
    let mut tags = Vec::new();
    let mut project = None;
    for (part_idx, raw_part) in meta.split(',').enumerate() {
        let part = raw_part.trim();
        if part_idx == 0 {
            kind = MemoryKind::parse(part);
        } else if part.eq_ignore_ascii_case("everywhere") || part.eq_ignore_ascii_case("global") {
            scope = MemoryScope::Global;
        } else if part.starts_with("this project") || part.starts_with("project ") {
            scope = MemoryScope::Project;
            if let Some(open) = part.find('(') {
                if let Some(end) = part[open + 1..].find(')') {
                    project = Some(part[open + 1..open + 1 + end].trim().to_string());
                }
            }
        } else if part.starts_with('#') {
            for token in part.split_whitespace() {
                if let Some(tag) = token.strip_prefix('#') {
                    if !tag.is_empty() {
                        tags.push(tag.to_string());
                    }
                }
            }
        }
    }
    Some(MemoryItem {
        id: id.to_string(),
        adapter_id: config.id.clone(),
        scope,
        kind,
        text: text.to_string(),
        tags,
        why,
        project,
        read_only: config.read_only,
        ..Default::default()
    })
}

fn split_header_and_body(input: &str) -> Option<(&str, &str)> {
    // Magpie timestamps end with `+HH:MM: ` or `Z: `; search for `: ` after the last comma.
    let search_from = input.rfind(',').unwrap_or(0);
    if let Some(rel) = input[search_from..].find(": ") {
        let cut = search_from + rel;
        return Some((&input[..cut], &input[cut + 2..]));
    }
    input.split_once(": ")
}

fn split_trailing_why(body: &str) -> (&str, Option<String>) {
    if let Some(stripped) = body.strip_suffix(')') {
        if let Some(idx) = stripped.rfind(" (why: ") {
            let text = stripped[..idx].trim();
            let why = stripped[idx + " (why: ".len()..].trim();
            if !why.is_empty() {
                return (text, Some(why.to_string()));
            }
        }
    }
    (body, None)
}

/// Parses a MailboxAdapter `list_channels` response (JSON or Magpie text lines).
pub fn parse_mailbox_channels_response(
    raw: &Value,
    config: &MailboxAdapterConfig,
) -> Vec<MailboxChannel> {
    if let Some(text) = extract_mcp_text(raw) {
        if let Ok(parsed_json) = serde_json::from_str::<Value>(text.trim()) {
            let channels = parse_mailbox_channels_json(&parsed_json, config);
            if !channels.is_empty() {
                return channels;
            }
        }
        return parse_mailbox_channels_text(&text, config);
    }
    parse_mailbox_channels_json(raw, config)
}

fn parse_mailbox_channels_json(
    value: &Value,
    config: &MailboxAdapterConfig,
) -> Vec<MailboxChannel> {
    let array = extract_array(
        value,
        config.mapping.items_field.as_deref(),
        &["channels", "agents", "rooms", "items", "data"],
    );
    let Some(array) = array else {
        return Vec::new();
    };
    array
        .iter()
        .filter_map(|item| {
            if let Some(name) = item.as_str() {
                let name = name.trim();
                return (!name.is_empty() && config.allows_channel(name)).then(|| MailboxChannel {
                    adapter_id: config.id.clone(),
                    name: name.to_string(),
                    ..Default::default()
                });
            }
            let obj = item.as_object()?;
            let name = first_str(obj, &["name", "channel", "id", "agent_name"])?;
            if !config.allows_channel(name) {
                return None;
            }
            Some(MailboxChannel {
                adapter_id: config.id.clone(),
                name: name.to_string(),
                message_count: obj
                    .get("messageCount")
                    .or_else(|| obj.get("message_count"))
                    .or_else(|| obj.get("count"))
                    .and_then(Value::as_u64)
                    .unwrap_or(0),
                last_seq: obj
                    .get("lastSeq")
                    .or_else(|| obj.get("last_seq"))
                    .and_then(Value::as_u64),
                last_author: first_str(obj, &["lastAuthor", "last_author", "from"])
                    .map(str::to_string),
                last_agent: first_str(obj, &["lastAgent", "last_agent", "agent"])
                    .map(str::to_string),
                last_at_text: first_str(obj, &["lastAt", "last_at", "updated_at"])
                    .map(str::to_string),
                last_at_ms: obj
                    .get("lastAtMs")
                    .or_else(|| obj.get("last_at_ms"))
                    .and_then(Value::as_u64)
                    .unwrap_or(0),
            })
        })
        .collect()
}

/// Parses Magpie `list_channels` lines:
/// `verve-workspaces: 304 messages, last 304 by 右键菜单 (codex) at 2026-12-27T23:35+08:00`
pub fn parse_mailbox_channels_text(
    text: &str,
    config: &MailboxAdapterConfig,
) -> Vec<MailboxChannel> {
    let mut channels = Vec::new();
    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with("No channels") {
            continue;
        }
        let Some((name, rest)) = line.split_once(':') else {
            continue;
        };
        let name = name.trim();
        if name.is_empty() || !config.allows_channel(name) {
            continue;
        }
        let message_count = rest
            .split_whitespace()
            .next()
            .and_then(|token| token.parse::<u64>().ok())
            .unwrap_or(0);
        let mut last_seq = None;
        let mut last_author = None;
        let mut last_agent = None;
        let mut last_at_text = None;
        if let Some((_, tail)) = rest.split_once("last ") {
            let mut parts = tail.splitn(2, " by ");
            if let Some(seq_str) = parts.next() {
                last_seq = seq_str.trim().parse::<u64>().ok();
            }
            if let Some(by_rest) = parts.next() {
                let (who_part, at_part) = by_rest
                    .rsplit_once(" at ")
                    .map_or((by_rest, None), |(w, a)| (w, Some(a.trim().to_string())));
                last_at_text = at_part;
                let (author, agent) = split_author_and_agent(who_part.trim());
                last_author = author;
                last_agent = agent;
            }
        }
        channels.push(MailboxChannel {
            adapter_id: config.id.clone(),
            name: name.to_string(),
            message_count,
            last_seq,
            last_author,
            last_agent,
            last_at_text,
            last_at_ms: 0,
        });
    }
    channels
}

/// Parses a MailboxAdapter `read` / `wait` response into normalized messages.
pub fn parse_mailbox_messages_response(
    raw: &Value,
    channel: &str,
    config: &MailboxAdapterConfig,
) -> Vec<MailboxMessage> {
    if let Some(text) = extract_mcp_text(raw) {
        if let Ok(parsed_json) = serde_json::from_str::<Value>(text.trim()) {
            let messages = parse_mailbox_messages_json(&parsed_json, channel, config);
            if !messages.is_empty() {
                return messages;
            }
        }
        return parse_mailbox_messages_text(&text, channel, config);
    }
    parse_mailbox_messages_json(raw, channel, config)
}

fn parse_mailbox_messages_json(
    value: &Value,
    channel: &str,
    config: &MailboxAdapterConfig,
) -> Vec<MailboxMessage> {
    let array = extract_array(
        value,
        config.mapping.items_field.as_deref(),
        &["messages", "entries", "items", "inbox", "data"],
    );
    let Some(array) = array else {
        return Vec::new();
    };
    array
        .iter()
        .enumerate()
        .filter_map(|(idx, item)| {
            let obj = item.as_object()?;
            let text = first_str(obj, &["text", "body", "body_md", "content", "message"])?;
            let seq = obj
                .get("seq")
                .or_else(|| obj.get("id"))
                .and_then(Value::as_u64)
                .unwrap_or((idx + 1) as u64);
            let id = first_str(obj, &["id"])
                .map(str::to_string)
                .unwrap_or_else(|| seq.to_string());
            let from = first_str(obj, &["from", "as", "author", "sender", "agent"])
                .unwrap_or("agent")
                .to_string();
            Some(MailboxMessage {
                id,
                adapter_id: config.id.clone(),
                channel: channel.to_string(),
                seq,
                from,
                agent: first_str(obj, &["agent"]).map(str::to_string),
                role: first_str(obj, &["as", "role", "subject"]).map(str::to_string),
                reply_to: obj.get("reply_to").or_else(|| obj.get("replyTo")).and_then(
                    |v| match v {
                        Value::String(s) => Some(s.clone()),
                        Value::Number(n) => Some(n.to_string()),
                        _ => None,
                    },
                ),
                text: text.to_string(),
                handoff_path: first_str(obj, &["handoff_path", "handoffPath", "handoff"])
                    .map(str::to_string),
                at_text: first_str(obj, &["at", "created_at", "timestamp"]).map(str::to_string),
                at_ms: obj
                    .get("atMs")
                    .or_else(|| obj.get("at_ms"))
                    .and_then(Value::as_u64)
                    .unwrap_or(0),
            })
        })
        .collect()
}

/// Parses Magpie-style `read` text output:
/// `#304 [2026-12-27T23:35+08:00] 右键菜单 (codex) (reply to #301): message text`
/// or multi-line blocks headed by `#<seq> ...`.
pub fn parse_mailbox_messages_text(
    text: &str,
    channel: &str,
    config: &MailboxAdapterConfig,
) -> Vec<MailboxMessage> {
    let mut messages: Vec<MailboxMessage> = Vec::new();
    for raw_line in text.lines() {
        let trimmed = raw_line.trim();
        if trimmed.starts_with("next:") || trimmed.starts_with("No messages") {
            continue;
        }
        if let Some(msg) = parse_numbered_message_header(trimmed, channel, config) {
            messages.push(msg);
        } else if let Some(last) = messages.last_mut() {
            if !last.text.is_empty() {
                last.text.push('\n');
            }
            last.text.push_str(raw_line);
        }
    }
    for message in &mut messages {
        message.text = message.text.trim().to_string();
    }
    messages
}

fn parse_numbered_message_header(
    line: &str,
    channel: &str,
    config: &MailboxAdapterConfig,
) -> Option<MailboxMessage> {
    let after_hash = line.strip_prefix('#')?;
    let digits_end = after_hash
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(after_hash.len());
    if digits_end == 0 {
        return None;
    }
    let seq = after_hash[..digits_end].parse::<u64>().ok()?;
    let rest = after_hash[digits_end..].trim();
    let (header, body) = match rest.split_once(": ") {
        Some((h, b)) => (h.trim(), b.trim()),
        None => (rest, ""),
    };
    let mut at_text = None;
    let mut header_rem = header;
    if let Some(after_bracket) = header_rem.strip_prefix('[') {
        if let Some((ts, next)) = after_bracket.split_once(']') {
            at_text = Some(ts.trim().to_string());
            header_rem = next.trim();
        }
    }
    let mut reply_to = None;
    if let Some(idx) = header_rem.find("reply to #") {
        let digits: String = header_rem[idx + "reply to #".len()..]
            .chars()
            .take_while(|c| c.is_ascii_digit())
            .collect();
        if !digits.is_empty() {
            reply_to = Some(digits);
        }
        header_rem = header_rem[..idx].trim().trim_end_matches('(').trim();
    }
    let (author, agent) = split_author_and_agent(header_rem);
    Some(MailboxMessage {
        id: seq.to_string(),
        adapter_id: config.id.clone(),
        channel: channel.to_string(),
        seq,
        from: author.unwrap_or_else(|| "agent".to_string()),
        agent,
        role: None,
        reply_to,
        text: body.to_string(),
        handoff_path: None,
        at_text,
        at_ms: 0,
    })
}

fn split_author_and_agent(raw: &str) -> (Option<String>, Option<String>) {
    if let Some(stripped) = raw.strip_suffix(')') {
        if let Some(open) = stripped.rfind(" (") {
            let author = stripped[..open].trim();
            let agent = stripped[open + 2..].trim();
            return (
                (!author.is_empty()).then(|| author.to_string()),
                (!agent.is_empty()).then(|| agent.to_string()),
            );
        }
    }
    let trimmed = raw.trim();
    ((!trimmed.is_empty()).then(|| trimmed.to_string()), None)
}

fn extract_array<'a>(
    value: &'a Value,
    hint: Option<&str>,
    fallbacks: &[&str],
) -> Option<&'a Vec<Value>> {
    if let Some(arr) = value.as_array() {
        return Some(arr);
    }
    let obj = value.as_object()?;
    if let Some(key) = hint {
        if let Some(arr) = obj.get(key).and_then(Value::as_array) {
            return Some(arr);
        }
    }
    for key in fallbacks {
        if let Some(arr) = obj.get(*key).and_then(Value::as_array) {
            return Some(arr);
        }
    }
    None
}

fn first_str<'a>(obj: &'a Map<String, Value>, keys: &[&str]) -> Option<&'a str> {
    keys.iter()
        .find_map(|key| obj.get(*key).and_then(Value::as_str).map(str::trim))
        .filter(|s| !s.is_empty())
}

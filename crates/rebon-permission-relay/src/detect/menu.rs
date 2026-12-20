//! 识别有焦点标记的单选菜单及需要用户去终端查看的未知布局。

use super::{context, indent, panel_text, Input, Kind, Prompt};

/// Codex 的命令授权标题是本次审批的起点。上方可能有用户输入的续行和
/// 运行状态；下方 Reason 可能本身也是问句，因此不能由最后一个问号推断边界。
fn codex_command_panel<'a>(rows: &'a [&'a str]) -> Option<&'a [&'a str]> {
    let title = rows.iter().rposition(|row| {
        row.trim()
            .eq_ignore_ascii_case("Would you like to run the following command?")
    })?;
    let panel = &rows[title..];
    // 旧授权指引或新一轮交互隔开了上一份审批，不能拿它为当前菜单补上下文。
    if panel[1..].iter().any(|row| {
        let s = row.trim_start();
        s.starts_with("› ")
            || s.starts_with("• ")
            || s.starts_with("▸ Running ")
            || s.eq_ignore_ascii_case("Press enter to confirm or esc to cancel")
    }) {
        return None;
    }
    Some(panel)
}

/// 选中行的文本起点和前缀后的内容。字节长度不等于终端列宽。
fn marked(row: &str) -> Option<(usize, &str)> {
    let left = row.trim_start_matches(' ');
    let body = left.strip_prefix(['❯', '›', '●', '▶', '▸', '►', '→', '>'])?;
    if !body.starts_with(' ') {
        return None;
    }
    let label = body.trim_start_matches(' ');
    Some((indent(row) + 1 + indent(body), label))
}

fn numbered(text: &str) -> Option<(usize, &str)> {
    let end = text.find(|c: char| !c.is_ascii_digit())?;
    let number = text[..end].parse::<usize>().ok()?;
    let label = text[end..]
        .strip_prefix(['.', ')', '、'])?
        .strip_prefix(' ')?;
    Some((number, label.trim_start()))
}

fn footer(text: &str) -> bool {
    let text = text.trim_start().to_ascii_lowercase();
    [
        "press enter",
        "enter ",
        "enter:",
        "esc ",
        "esc:",
        "tab:",
        "space ",
        "↑",
        "↓",
        "↵",
        "⏎",
        "按回车",
        "回车",
        "上下选择",
    ]
    .iter()
    .any(|prefix| text.starts_with(prefix))
}

fn local(text: &str) -> Prompt {
    // 无法定位的菜单只转告最后的问句，避免把整段终端历史抄进只读提醒。
    let summary = text
        .lines()
        .rev()
        .find(|line| line.ends_with(['?', '？']) && !super::typed_or_quoted(line))
        .unwrap_or("Review the full request in the terminal.");
    Prompt::notice(Kind::Question, summary)
}

/// 无编号列表只能依据缩进判断选项。仅允许含义明确的确认词，
/// 避免同列的命令、路径或说明被算成一次额外的方向键。
fn confirmation_label(label: &str) -> bool {
    let lower = label.to_ascii_lowercase();
    let word = lower
        .split([' ', ',', '，', '.', '。', '(', '（'])
        .next()
        .unwrap_or_default();
    matches!(
        word,
        "yes"
            | "no"
            | "allow"
            | "deny"
            | "reject"
            | "approve"
            | "accept"
            | "continue"
            | "proceed"
            | "cancel"
            | "exit"
            | "always"
            | "never"
            | "是"
            | "否"
            | "允许"
            | "拒绝"
            | "同意"
            | "取消"
            | "确定"
            | "继续"
            | "允许一次"
            | "仅允许一次"
            | "始终允许"
    )
}

/// 有些终端只通过反色标记当前选择。只要仍能看见菜单，就不能把末行的
/// “Press Enter to confirm” 当成独立的回车确认，代用户选中未知项。
pub(super) fn unmarked(rows: &[&str]) -> Option<Prompt> {
    let (&last, preceding) = rows.split_last()?;
    let hint = last.to_ascii_lowercase();
    if !(footer(last) || super::ENTER.is_match(last))
        || ![
            "confirm", "select", "continue", "proceed", "确认", "选择", "继续",
        ]
        .iter()
        .any(|s| hint.contains(s))
    {
        return None;
    }
    let menu = preceding
        .iter()
        .rev()
        .filter(|s| !s.is_empty())
        .take(5)
        .any(|s| {
            numbered(s.trim_start()).is_some()
                || marked(s).is_some()
                || confirmation_label(s.trim())
        });
    // 无编号也无光标时，问题后面的多行文字可能是靠反色选中的列表。
    // 末行 Enter 只是在教用户如何作答，不能据此批准当前的默认值。
    let unmarked = preceding
        .iter()
        .rposition(|s| s.ends_with(['?', '？', ':', '：']))
        .is_some_and(|i| preceding[i + 1..].iter().filter(|s| !s.is_empty()).count() >= 2);
    (menu || unmarked).then(|| local(&context(rows)))
}

pub(super) fn detect(rows: &[&str]) -> Option<Prompt> {
    let cursor = rows.iter().rposition(|row| marked(row).is_some())?;
    let (column, active) = marked(rows[cursor])?;
    let number = numbered(active).map(|(n, _)| n);
    if active.is_empty() || rows[cursor].trim_start().starts_with('●') && number.is_none() {
        return None;
    }

    // 由光标所在行向上找到首项。只接受完整、连续的编号，不能把滚动后的一段
    // 当成第一个选项，也不能把折行计为一次额外的方向键。
    let mut first = cursor;
    let mut remaining = number;
    let mut ambiguous = false;
    while first > 0 && remaining != Some(1) {
        let previous = rows[first - 1];
        let body = previous.trim_start();
        if indent(previous) < column || body.is_empty() || body.ends_with(['?', '？']) {
            break;
        }
        if remaining.is_none() && !confirmation_label(body) {
            ambiguous = !body.starts_with("$ ");
            break;
        }
        if indent(previous) == column && remaining.is_some() {
            remaining = numbered(body).map(|(n, _)| n);
            remaining?;
        }
        first -= 1;
    }
    let mut end = rows.len();
    while end > cursor + 1 && (rows[end - 1].is_empty() || footer(rows[end - 1])) {
        end -= 1;
    }
    let hints = rows[end..].join(" ").to_ascii_lowercase();
    let above = &rows[..first];
    let command_panel = codex_command_panel(above);
    let question = command_panel.map_or_else(|| context(above), panel_text);

    // Rebon 的问卷有一个可编辑行和单独的“继续聊天”行，其间还可能有预览。
    // 多选、自由输入等状态不能仅凭屏幕判断一次 Enter 的含义。
    if rows.last()?.ends_with(". Chat about this") {
        return Some(local(&question));
    }
    if end - first < 2 {
        return (number.is_some() && !hints.trim().is_empty()).then(|| local(&question));
    }
    let mut options: Vec<String> = Vec::new();
    let mut selected = 0;
    ambiguous |= hints.contains("space to") || hints.contains("空格");
    for (row, &raw) in rows.iter().enumerate().take(end).skip(first) {
        let body = if row == cursor {
            selected = options.len();
            active
        } else {
            if indent(raw) < column || raw.is_empty() || footer(raw) || marked(raw).is_some() {
                return None;
            }
            if indent(raw) > column {
                let label = options.last_mut()?;
                label.push(' ');
                label.push_str(raw.trim());
                continue;
            }
            raw.trim_start()
        };
        let label = match (number, numbered(body)) {
            (Some(_), Some((n, text))) if options.len() + 1 == n => text,
            (None, None) => body,
            _ => return Some(local(&question)),
        };
        ambiguous |= number.is_none() && !confirmation_label(label)
            || label.starts_with(['[', '☐', '☑', '◯', '○', '◉', '☒'])
            || label.contains("<type note>")
            || label == "Type something."
            || label.to_ascii_lowercase().contains("(disabled)");
        options.push(label.to_owned());
    }
    if options.len() < 2 {
        return None;
    }
    // Enter 也可能打开预览、备注、编辑器，不能只检查它是否出现在提示里。
    let has_enter = [
        "enter to confirm",
        "enter to select",
        "enter to submit",
        "enter: submit",
        "enter: confirm",
        "enter: select",
        "enter confirm",
        "enter select",
        "enter submit",
        "回车确认",
        "回车选择",
        "回车提交",
    ]
    .iter()
    .any(|hint| hints.contains(hint));
    if !has_enter && (hints.contains("enter") || hints.contains("回车")) {
        return Some(local(&question));
    }
    let has_question = question.contains(['?', '？']) || question.ends_with([':', '：']);
    let familiar = rows[cursor].trim_start().starts_with(['❯', '›', '●']);
    if !has_enter {
        if !familiar || number.is_none() {
            return (has_question && !hints.is_empty()).then(|| local(&question));
        }
        // 有些启动菜单（例如 Codex 的后台服务设置冲突）没有问号和操作提示。
        // 可以提醒用户查看，但不推测编号列表是否支持 Enter。
        if !has_question {
            let prompt_above = rows[..first].iter().any(|line| line.ends_with(['?', '？']));
            return (!question.is_empty() || prompt_above).then(|| local(&question));
        }
    }
    if ambiguous || question.is_empty() {
        return Some(local(&question));
    }
    let kind = if let Some(panel) = command_panel {
        // 标题和理由不能代替实际执行内容。仅有 Environment/Reason 的半帧只提醒。
        if !panel.iter().any(|line| {
            line.trim_start()
                .strip_prefix("$ ")
                .is_some_and(|cmd| !cmd.trim().is_empty())
        }) {
            return Some(local(&question));
        }
        Kind::Confirm
    } else if options
        .first()
        .is_some_and(|s| s.starts_with("Yes, proceed (y)"))
        && options
            .last()
            .is_some_and(|s| s.contains("tell Codex what to do differently"))
    {
        // 已经滚出屏幕或没有画全的授权，不能仅凭底部选项让用户确认。
        return Some(Prompt::notice(
            Kind::Confirm,
            "Review the full request in the terminal.",
        ));
    } else {
        Kind::Choice
    };
    Some(Prompt {
        kind,
        text: question,
        options,
        input: Input::Select(selected),
    })
}

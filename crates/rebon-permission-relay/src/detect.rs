//! 从已经完成 VT 解析的屏幕底部识别提问。只读屏幕，不自行写入终端。
//! 普通文本无法证明 CLI 当前的键位，只有明确的交互形式才提供可回传选项。

use std::sync::LazyLock;

use regex::Regex;

use crate::attention::{Kind, MAX_OPTIONS, MAX_OPTION_BYTES, MAX_TEXT_BYTES};

mod menu;

#[cfg(test)]
mod tests;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Prompt {
    pub kind: Kind,
    pub text: String,
    pub options: Vec<String>,
    input: Input,
}

/// 每种答复只能产生本地定义的按键；屏幕文字与外部答复都不能组成任意输入。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Input {
    LocalOnly,
    Select(usize),
    YesNo,
    Words,
    SingleKey,
    Enter,
}

impl Prompt {
    pub fn notice(kind: Kind, text: &str) -> Self {
        Self {
            kind,
            text: text.to_owned(),
            options: Vec::new(),
            input: Input::LocalOnly,
        }
    }

    pub fn same_question(&self, other: &Self) -> bool {
        self.kind == other.kind
            && self.text == other.text
            && self.options == other.options
            && (self.input == other.input
                || matches!(
                    (self.input, other.input),
                    (Input::Select(_), Input::Select(_))
                ))
    }

    /// 调用方已复核问题、会话和用户选择。方向键以最新屏幕上的光标为起点。
    pub fn keys_for(&self, option: usize, application_cursor: bool) -> Option<Vec<u8>> {
        self.options.get(option)?;
        let keys = match self.input {
            Input::LocalOnly => return None,
            Input::Select(current) => {
                let prefix = if application_cursor { b'O' } else { b'[' };
                let direction = if option < current { b'A' } else { b'B' };
                let mut bytes = [0x1b, prefix, direction].repeat(option.abs_diff(current));
                bytes.push(b'\r');
                bytes
            }
            Input::YesNo => [b"y\r", b"n\r"].get(option)?.to_vec(),
            Input::Words => [b"yes\r".as_slice(), b"no\r"].get(option)?.to_vec(),
            Input::SingleKey => vec![*b"yn".get(option)?],
            Input::Enter => vec![b'\r'],
        };
        Some(keys)
    }
}

/// 与协议的长度上限保持一致。过长或敏感的屏幕不能截成看似完整的授权问题。
fn checked(prompt: Prompt) -> Prompt {
    if prompt.text.trim().is_empty()
        || prompt.text.len() > MAX_TEXT_BYTES
        || prompt.options.len() > MAX_OPTIONS
        || prompt
            .options
            .iter()
            .any(|s| s.trim().is_empty() || s.len() > MAX_OPTION_BYTES)
    {
        return Prompt::notice(Kind::Question, "Review the full request in the terminal.");
    }
    if contains_sensitive_text(&prompt.text)
        || prompt.options.iter().any(|s| contains_sensitive_text(s))
    {
        return Prompt::notice(
            Kind::Question,
            "Sensitive input requested. Check the terminal.",
        );
    }
    if !prompt.options.is_empty() {
        // 弹窗会折行。只有空格、大小写或编号不同的同名按钮无法可靠区分。
        let mut labels = std::collections::HashSet::new();
        let elided = |line: &str| line.contains('…') || line.contains("...");
        if missing_target(&prompt.text)
            || elided(&prompt.text)
            || prompt.options.iter().any(|label| {
                elided(label)
                    || !labels.insert(
                        label
                            .split_whitespace()
                            .collect::<Vec<_>>()
                            .join(" ")
                            .to_lowercase(),
                    )
            })
        {
            return Prompt::notice(Kind::Question, "Review the full request in the terminal.");
        }
    }
    prompt
}

// 指向下一行的命令或上一块差异必须同时可见。标题代替不了目标。
fn missing_target(text: &str) -> bool {
    if text.contains('\n') {
        return false;
    }
    let lower = text.to_ascii_lowercase();
    [
        "following command",
        "command above",
        "changes above",
        "以下命令",
        "下列命令",
        "上述命令",
        "上述变更",
    ]
    .iter()
    .any(|description| lower.contains(description))
}

/// 识别不能直接放进通知的凭据、口令输入、终端控制符和双向文字控制符。
/// 供原生问答与嵌套 CLI 共用；这是保守的提示判断，不能代替完整的凭据过滤器。
pub fn contains_sensitive_text(text: &str) -> bool {
    SENSITIVE.is_match(text)
        || text.chars().any(|c| {
            (c.is_control() && c != '\n')
                || matches!(c, char::REPLACEMENT_CHARACTER | '\u{061c}' | '\u{200b}' | '\u{200e}' | '\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2060}' | '\u{2066}'..='\u{2069}' | '\u{feff}')
        })
}

static SENSITIVE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"(?i)password|passwd|passphrase|secret|credentials?\b|(?:api|private)[ _-]?key|",
        r"authorization\s*[:=]|bearer\s|(?:^|[^\w])\.env(?:\b|_)|",
        r"\b(?:AKIA|ASIA)[A-Z0-9]{16}\b|\beyJ[\w-]{8,}\.[\w-]{8,}\.|",
        r"\b(?:token|otp|2fa|mfa|pin)\b|(?:access|auth|refresh)[ _-]?token|verification code|",
        r"(?:\bsk-|gh[pousr]_|github_pat_|AIza|ya29\.|xox[baprs]-)[a-z0-9_.-]{5,}|",
        r"://\S+:\S+@|[?&](?:key|token|signature)=\S|[_-](?:key|token)\s*=|cookie:\s*\S|",
        r"密码|口令|验证码|密钥|令牌|私钥|助记词|登录凭据|身份凭证"
    ))
    .unwrap()
});

fn strip_box(line: &str) -> &str {
    let line = line.trim_end_matches(' ');
    let frame = line.trim_start_matches(' ');
    for rail in ['│', '┃', '║'] {
        if let Some(body) = frame.strip_prefix(rail).and_then(|s| s.strip_suffix(rail)) {
            return body.trim_end_matches(' ');
        }
    }
    line
}

fn rule(line: &str) -> bool {
    let s = line.trim();
    !s.is_empty() && s.chars().all(|c| "─━═╭╮╰╯┌┐└┘╔╗╚╝".contains(c))
}

fn typed_or_quoted(line: &str) -> bool {
    let s = line.trim_start();
    s.starts_with(['❯', '›', '>', '$', '#', '%'])
        || s.starts_with("PS ")
        || s.as_bytes().get(1..3) == Some(b":\\") && s.contains('>')
        || s.split_once("$ ")
            .is_some_and(|(prefix, _)| prefix.contains(['@', ':']))
        || ["Example:", "example:", "e.g.", "示例：", "例如："]
            .iter()
            .any(|prefix| s.starts_with(prefix))
        || s.starts_with("echo ")
        || s.starts_with("printf ")
        || s.starts_with('\x60')
}

/// 保留命令、路径、说明和差异等上下文；排除上轮输入和输出。
fn context(lines: &[&str]) -> String {
    let start = lines.iter().rposition(|line| {
        let s = line.trim_start();
        rule(s) || ["❯ ", "› ", "• ", "● "].iter().any(|p| s.starts_with(p))
    });
    let mut body = &lines[start.map_or(0, |i| i + 1)..];
    // 没有面板边界的菜单从问题开始。若命令在问题上方，必须保留该命令，
    // 即使两者间隔了空行；Claude 的带框面板保留完整的工作区路径或差异。
    if start.is_none() {
        if let Some(question) = body
            .iter()
            .rposition(|line| !typed_or_quoted(line) && line.ends_with(['?', '？']))
        {
            let stem = body[question].trim().trim_end_matches(['?', '？']);
            let previous = body[..question].iter().rposition(|line| !line.is_empty());
            let from = match previous {
                Some(i) if explicit_command(body[i]) => i,
                Some(i) if CONTEXTUAL.is_match(stem) => {
                    if i + 1 != question || typed_or_quoted(body[i]) {
                        return String::new();
                    }
                    i
                }
                _ => question,
            };
            body = &body[from..];
        }
    }
    panel_text(body)
}

/// 只去掉面板的公共左边距和首尾空行，保留理由、命令续行、内部空行及相对缩进。
fn panel_text(body: &[&str]) -> String {
    if body.len() > 32 {
        return String::new();
    }
    let indent = body
        .iter()
        .filter(|s| !s.is_empty())
        .map(|s| indent(s))
        .min()
        .unwrap_or(0);
    body.iter()
        .map(|s| s.get(indent..).unwrap_or_default())
        .collect::<Vec<_>>()
        .join("\n")
        .trim_matches('\n')
        .to_owned()
}

fn indent(s: &str) -> usize {
    s.len() - s.trim_start_matches(' ').len()
}

static YES_NO: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"(?ix)(?:",
        r"(?P<key>[\[(]y[\])](?:es|\s*yes)\s*[/,|· ]*\s*[\[(]n[\])](?:o|\s*no)|",
        r"press\s+y\s*(?:or|/)\s*n)|",
        r"[\[(（]\s*(?:(?P<word>yes\s*/\s*no)|y\s*(?:/|or)\s*n)\s*[\])）]|",
        r"[?？]\s*y\s*/\s*n",
        r")\s*[:：?？]?$"
    ))
    .unwrap()
});

/// “Continue?” 等短问句需要相邻说明。自带目标的完整问题只转发问题本身。
static CONTEXTUAL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"(?i)^(?:(?:are you sure (?:that )?you (?:want|wish) to |",
        r"(?:do|would) you (?:like|want|wish) (?:me )?to |should (?:i|we) |(?:is it )?ok(?:ay)? to )?",
        r"(?:continue|proceed|go ahead|are you sure|confirm|approve|agree|allow|apply|accept|run|execute)",
        r"(?:\s+(?:this|that|these|the|it|now|changes?|commands?|action|operation|anyway|following|above|below))*",
        r"|(?:你|您)?(?:是否|确认|继续|允许|同意|确定|执行|要|操作|变更|更改|命令|吗|上述|以下|此|该|这些)+)$"
    ))
    .unwrap()
});

fn explicit_command(line: &str) -> bool {
    line.trim_start()
        .strip_prefix("$ ")
        .is_some_and(|cmd| !cmd.trim().is_empty() && !typed_or_quoted(cmd))
}

fn confirmation_text(rows: &[&str], stem: &str) -> String {
    let (last, previous) = rows.split_last().expect("the prompt occupies the last row");
    let question = stem.trim_end_matches([' ', '：', ':', '?', '？']);
    if !question.is_empty() && !CONTEXTUAL.is_match(question) {
        return last.trim().to_owned();
    }
    let Some(end) = previous.iter().rposition(|s| !s.is_empty()) else {
        return last.trim().to_owned();
    };
    // 明确标出的命令单独占一行。不要把命令之前的历史和之后的输出
    // 一起当成批准对象，也不能因为留了一行空白就把旧日志带过来。
    if explicit_command(previous[end]) {
        return context(&rows[end..]);
    }
    let start = previous[..=end]
        .iter()
        .rposition(|line| line.trim().is_empty() || rule(line))
        .map_or(0, |i| i + 1);
    let block = &previous[start..end + 1];
    if block.len() > 4
        || end + 1 != previous.len()
        || block.iter().any(|line| typed_or_quoted(line))
    {
        return String::new();
    }
    context(&rows[start..])
}

static ENTER: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"(?i)^(?:(?:press|hit)\s+(?:enter|return)\s+to\s+(?:continue|confirm|proceed)|",
        r"(?:请)?按(?:下)?\s*(?:回车|enter)\s*(?:键)?\s*(?:继续|确认))[.。…!！ ]*$"
    ))
    .unwrap()
});

fn confirmation(lines: &[&str], last: &str) -> Option<Prompt> {
    let (input, stem) = if let Some(captures) = YES_NO.captures(last) {
        let input = if captures.name("key").is_some() {
            Input::SingleKey
        } else if captures.name("word").is_some() {
            Input::Words
        } else {
            Input::YesNo
        };
        (input, &last[..captures.get(0)?.start()])
    } else if ENTER.is_match(last) {
        (Input::Enter, "")
    } else {
        return None;
    };
    let text = confirmation_text(lines, stem);
    if input != Input::Enter
        && stem.trim().is_empty()
        && !text
            .lines()
            .any(|line| line.starts_with("$ ") || line.ends_with(['?', '？', ':', '：']))
    {
        return Some(Prompt::notice(
            Kind::Question,
            "Review the full request in the terminal.",
        ));
    }
    let options = if input == Input::Enter {
        vec!["Enter".to_owned()]
    } else {
        vec!["Yes".to_owned(), "No".to_owned()]
    };
    Some(Prompt {
        kind: Kind::Confirm,
        text,
        options,
        input,
    })
}

fn status(line: &str) -> bool {
    let line = line.to_ascii_lowercase();
    [
        "esc to interrupt",
        "esc interrupt",
        "esc to stop",
        "esc to cancel,",
        "ctrl+c to stop",
        "esc 中断",
        "esc 以中断",
        "esc 停止",
    ]
    .iter()
    .any(|hint| line.contains(hint))
}

pub fn is_working(lines: &[String]) -> bool {
    lines
        .iter()
        .rev()
        .map(|s| strip_box(s).trim())
        .filter(|s| !s.is_empty())
        .take(10)
        .any(|line| !typed_or_quoted(line) && status(line))
}

fn empty_composer(line: &str) -> bool {
    let Some(text) = line.trim().strip_prefix(['❯', '›', '>']) else {
        return false;
    };
    let text = text.trim_start();
    text.is_empty()
        || text.starts_with("Ask Codex to do anything")
        || text.starts_with("Type your message")
        || text.starts_with("Ask anything")
        || text.starts_with("Try \"")
}

pub fn is_idle_prompt(lines: &[String]) -> bool {
    !is_working(lines)
        && lines
            .iter()
            .rev()
            .map(|s| strip_box(s).trim())
            .filter(|s| !s.is_empty())
            .take(5)
            .any(empty_composer)
}

fn explicit_wait(s: &str) -> bool {
    let lower = s.to_ascii_lowercase();
    let status = lower
        .trim_start_matches(|c: char| c.is_whitespace() || "•●○⚠⏳!…".contains(c))
        .trim_start_matches("正在");
    [
        "waiting for user",
        "waiting for input",
        "waiting for a response",
        "awaiting input",
        "awaiting approval",
        "awaiting confirmation",
        "waiting for approval",
        "waiting for confirmation",
        "permission required",
        "permission requested",
        "press any key",
        "等待用户",
        "等待输入",
        "等待确认",
        "等待批准",
        "等待回复",
        "需要确认",
        "需要授权",
        "请按任意键",
    ]
    .iter()
    .any(|word| status.starts_with(word))
}

fn free_question(line: &str) -> bool {
    let text = line.trim().to_ascii_lowercase();
    text.ends_with(['?', '？'])
        || text.ends_with("? (y)")
        || text.ends_with("（是/否）")
        || text.ends_with("(是/否)")
        || text.contains("[y]") && text.contains("[n]") && text.contains("[?]")
        || text.contains("[a] allow") && text.contains("[d] deny")
        || text.contains("enter to confirm") && text.contains("esc to cancel")
        || (text.ends_with([':', '：'])
            && (SENSITIVE.is_match(&text)
                || [
                    "enter ", "please ", "type ", "select ", "choose ", "输入", "选择", "请",
                    "确认",
                ]
                .iter()
                .any(|s| text.starts_with(s))))
}

fn horizontal_menu(rows: &[&str]) -> Option<Prompt> {
    // OpenCode 等横排菜单仅用反色标出当前项。文本快照只发提醒，不猜测选中项。
    let tail = &rows[rows.len().saturating_sub(6)..];
    let options = tail.iter().rposition(|line| {
        let s = line.to_ascii_lowercase();
        s.contains("allow once") && (s.contains("reject") || s.contains("deny"))
            || s.contains("允许一次") && s.contains("拒绝")
    })?;
    if tail[options + 1..].iter().any(|s| {
        let s = s.to_ascii_lowercase();
        !s.is_empty() && !s.contains("enter") && !s.contains("esc") && !s.contains("回车")
    }) {
        return None;
    }
    let title = tail[..options]
        .iter()
        .rposition(|s| explicit_wait(s))
        .unwrap_or(options);
    Some(Prompt::notice(
        Kind::Waiting,
        &context(&tail[title..=options]),
    ))
}

pub fn detect(lines: &[String]) -> Option<Prompt> {
    let end = lines.iter().rposition(|line| !line.trim().is_empty())? + 1;
    let mut rows: Vec<_> = lines[end.saturating_sub(64)..end]
        .iter()
        .map(|s| strip_box(s))
        .collect();
    while rows
        .last()
        .is_some_and(|s| s.is_empty() || s.trim().starts_with(['╰', '└', '╚']) && rule(s))
    {
        rows.pop();
    }
    let last = rows.last()?.trim();
    if rows
        .iter()
        .filter(|line| {
            let s = line.trim_start();
            s.starts_with("\x60\x60\x60") || s.starts_with("~~~")
        })
        .count()
        % 2
        != 0
    {
        return None;
    }
    if let Some(menu) = menu::detect(&rows).or_else(|| menu::unmarked(&rows)) {
        return Some(checked(menu));
    }
    if !typed_or_quoted(last) {
        if let Some(menu) = horizontal_menu(&rows) {
            return Some(checked(menu));
        }
        if let Some(prompt) = confirmation(&rows, last) {
            return Some(checked(prompt));
        }
        if explicit_wait(last) {
            return Some(checked(Prompt::notice(Kind::Waiting, last)));
        }
    }
    if is_working(lines) {
        return None;
    }
    // 回合结束后的追问可能出现在空输入框上方。只提醒，不把自然语言翻译成按键。
    let message = match rows.iter().rposition(|s| empty_composer(s)) {
        Some(i) if rows.len() - i <= 5 => rows[..i]
            .iter()
            .rev()
            .find(|s| !s.is_empty() && !rule(s))?
            .trim(),
        _ => last,
    };
    if typed_or_quoted(message) {
        return None;
    }
    // 空输入框上方也可能是 CLI 主动要求用户操作，不能把这种状态降为普通空闲。
    if free_question(message) {
        Some(checked(Prompt::notice(Kind::Question, message)))
    } else if explicit_wait(message) {
        Some(checked(Prompt::notice(Kind::Waiting, message)))
    } else {
        None
    }
}

//! 在 Code 和 Desktop 间共享同一组真实屏幕布局回归。

use super::*;

fn rows(screen: &str) -> Vec<String> {
    screen.lines().map(str::to_string).collect()
}

fn prompt(screen: &str) -> Prompt {
    detect(&rows(screen)).unwrap_or_else(|| panic!("missed {screen:?}"))
}

#[test]
fn codex_commands_and_wrapped_options_belong_to_the_question() {
    let screen = "• Running …\n\n  Would you like to run the following command?\n\n  Reason: 运行测试\n  $ cargo test\n\n› 1. Yes, proceed (y)\n  2. Yes, and remember\n     this command (p)\n  3. No, stop (esc)\n\n  Press enter to confirm or esc to cancel";
    let choice = prompt(screen);
    assert_eq!(choice.kind, Kind::Confirm);
    assert_eq!(
        choice.options,
        [
            "Yes, proceed (y)",
            "Yes, and remember this command (p)",
            "No, stop (esc)"
        ]
    );
    assert!(choice.text.contains("Reason: 运行测试"));
    assert!(choice.text.contains("$ cargo test"));
    assert!(!choice.text.contains("Running"));
    assert_eq!(choice.keys_for(0, false).unwrap(), b"\r");
    assert_eq!(choice.keys_for(2, false).unwrap(), b"\x1b[B\x1b[B\r");
    assert_eq!(choice.keys_for(3, false), None);

    let moved = prompt(&screen.replace("› 1.", "  1.").replace("  3.", "› 3."));
    assert!(choice.same_question(&moved));
    assert_eq!(moved.keys_for(0, true).unwrap(), b"\x1bOA\x1bOA\r");
    assert!(!choice.same_question(&prompt(&screen.replace("cargo test", "cargo build"))));
    assert!(!choice.same_question(&prompt(&screen.replace("remember", "allow"))));
}

// Codex 0.179.0。原始用户输入和运行状态都在同一个终端页面上，理由本身也以问号结尾。
const CODEX_HISTORY: &str = concat!(
    "  >_ OpenAI Codex (v0.179.0)\n",
    "     /work/demo\n\n",
    "› A user request that wraps onto another physical line.\n",
    "  PRIVATE_HISTORY password=unrelated\n",
    "  This input must never be part of a permission card.\n\n",
    "    ▸ Running Set-Content -LiteralPath .\\note.txt\n",
    "\n\n\n\n\n\n\n\n\n\n",
);
const CODEX_PANEL: &str = concat!(
    "  Would you like to run the following command?\n\n",
    "  Environment: local\n\n",
    "  Reason: 是否允许在当前目录中创建 note.txt？\n\n",
    "  $ Set-Content -LiteralPath .\\note.txt -Value 'HELLO'\n",
    "    -Encoding utf8 -NoNewline\n\n\n",
);
const CODEX_OPTIONS: &str = concat!(
    "› 1. Yes, proceed (y)\n",
    "  2. Yes, and don't ask again for commands that start with \x60Set-Content\n",
    "     -LiteralPath \".\\\\note.txt\" -Value HELLO -Encoding utf8 -NoNewline\x60 (p)\n",
    "  3. No, and tell Codex what to do differently (esc)\n\n",
    "  Press enter to confirm or esc to cancel\n",
);

#[test]
fn codex_execution_uses_only_the_current_approval_panel() {
    let p = prompt(&format!("{CODEX_HISTORY}{CODEX_PANEL}{CODEX_OPTIONS}"));
    assert_eq!(p.kind, Kind::Confirm);
    assert_eq!(
        p.text,
        concat!(
            "Would you like to run the following command?\n\n",
            "Environment: local\n\n",
            "Reason: 是否允许在当前目录中创建 note.txt？\n\n",
            "$ Set-Content -LiteralPath .\\note.txt -Value 'HELLO'\n",
            "  -Encoding utf8 -NoNewline",
        )
    );
    assert_eq!(
        p.options,
        [
            "Yes, proceed (y)",
            "Yes, and don't ask again for commands that start with \x60Set-Content -LiteralPath \".\\\\note.txt\" -Value HELLO -Encoding utf8 -NoNewline\x60 (p)",
            "No, and tell Codex what to do differently (esc)",
        ]
    );
    assert_eq!(p.keys_for(0, false).unwrap(), b"\r");
    assert_eq!(p.keys_for(1, false).unwrap(), b"\x1b[B\r");
    let moved = CODEX_OPTIONS
        .replace("› 1.", "  1.")
        .replace("  3.", "› 3.");
    let q = prompt(&format!("{CODEX_PANEL}{moved}"));
    assert!(p.same_question(&q));
    assert_eq!(q.keys_for(0, false).unwrap(), b"\x1b[A\x1b[A\r");
    for changed in [
        CODEX_PANEL.replace("local", "container"),
        CODEX_PANEL.replace("当前目录", "其他目录"),
        CODEX_PANEL.replace("HELLO", "BYE"),
        CODEX_PANEL.replace("-NoNewline", "-Append"),
    ] {
        let q = prompt(&format!("{changed}{CODEX_OPTIONS}"));
        assert!(!p.same_question(&q));
    }
    let q = prompt(&format!(
        "{CODEX_PANEL}{CODEX_OPTIONS}{CODEX_HISTORY}{CODEX_PANEL}{CODEX_OPTIONS}"
    ));
    assert!(p.same_question(&q));
}

#[test]
fn incomplete_or_private_codex_approvals_cannot_send_keys() {
    for panel in [
        CODEX_PANEL.split_once("  $ ").unwrap().0.to_owned(),
        CODEX_PANEL.replace("$ Set-Content", "$ ..."),
        CODEX_PANEL.replace("-Encoding utf8", "--password PRIVATE"),
        CODEX_PANEL.split_once("command?\n\n").unwrap().1.to_owned(),
    ] {
        let p = prompt(&format!("{panel}{CODEX_OPTIONS}"));
        assert!(p.options.is_empty(), "{p:?}");
        assert!(!p.text.contains("PRIVATE"));
        assert!(p.keys_for(0, false).is_none());
    }
    let p = prompt(
        "Which test suite?\n› 1. Unit\n  2. Integration\nPress enter to confirm or esc to cancel",
    );
    assert_eq!(p.kind, Kind::Choice);
    assert_eq!(p.options, ["Unit", "Integration"]);
}

#[test]
fn claude_file_edit_and_trust_preserve_the_target() {
    let edit = prompt("❯ original user message\n● Write\n────────────\n Create file\n 文件.txt\n╌╌╌╌╌╌╌╌\n  1 hi\n╌╌╌╌╌╌╌╌\n Do you want to create 文件.txt?\n   1. Yes\n ❯ 2. Yes, for this session\n   3. No\n\n Esc to cancel · Tab to amend\n\n");
    assert_eq!(edit.options, ["Yes", "Yes, for this session", "No"]);
    assert_eq!(edit.keys_for(2, true).unwrap(), b"\x1bOB\r");
    assert!(edit.text.contains("1 hi"));
    assert!(!edit.text.contains("original user message"));
    let trust = prompt("────────────\n Accessing workspace:\n /tmp/project\n\n Is this a project you trust?\n\n ❯ No, exit\n   Yes, I trust this folder\n\n Enter to confirm · Esc to cancel");
    assert!(trust.text.contains("/tmp/project"));
    assert_eq!(trust.options, ["No, exit", "Yes, I trust this folder"]);
}

#[test]
fn gemini_rebon_and_localized_menus() {
    let gemini = prompt("╭─────────────────────────────╮\n│   cargo test                │\n│   Allow execution of cargo? │\n│                             │\n│   ● 1. Allow once           │\n│     2. No, suggest changes  │\n╰─────────────────────────────╯");
    assert_eq!(gemini.options, ["Allow once", "No, suggest changes"]);
    assert!(gemini.text.contains("cargo test"));
    let rebon = prompt("── Allow Bash? ──────\n cargo fmt\n\n   Allow once\n ❯ Allow always\n   Deny\n\n Tab: append text · Enter: submit · ↑/↓: choose option · Esc: cancel");
    assert_eq!(rebon.options, ["Allow once", "Allow always", "Deny"]);
    assert_eq!(rebon.keys_for(0, false).unwrap(), b"\x1b[A\r");
    let chinese =
        prompt("请选择执行方式：\n❯ 1. 运行测试\n  2. 跳过\n↑↓ 选择 · 回车确认 · Esc 取消");
    assert_eq!(chinese.options, ["运行测试", "跳过"]);
}

#[test]
fn line_confirmation_never_accepts_a_default_for_the_user() {
    for screen in [
        "Continue? [y/N] ",
        "继续操作？(Y/n)：",
        "Apply changes? (y/n)",
        "Allow? [ y / n ]:",
        "Proceed? y/n",
    ] {
        let p = prompt(screen);
        assert_eq!(p.kind, Kind::Confirm);
        assert_eq!(p.keys_for(0, false).unwrap(), b"y\r");
        assert_eq!(p.keys_for(1, true).unwrap(), b"n\r");
        assert_eq!(p.keys_for(2, false), None);
    }
    let long = prompt("Confirm changes? (yes/no)");
    assert_eq!(long.keys_for(0, false).unwrap(), b"yes\r");
    assert_eq!(long.keys_for(1, false).unwrap(), b"no\r");
    for screen in [
        "Continue? (y)es / (n)o",
        "Continue? [Y]es / [N]o",
        "Proceed? Press y or n",
        "Proceed? [y] Yes · [n] No",
    ] {
        let single = prompt(screen);
        assert_eq!(single.keys_for(0, false).unwrap(), b"y");
        assert_eq!(single.keys_for(1, false).unwrap(), b"n");
    }
    assert_ne!(
        prompt("Read a\nContinue? [Y/n]").text,
        prompt("Read b\nContinue? [Y/n]").text
    );
}

#[test]
fn only_the_question_and_required_context_leave_the_terminal() {
    let self_contained = "Write config.json? [Y/n]";
    let p = prompt(&format!(
        "user notes\n\nprior unrelated work\n{self_contained}"
    ));
    assert_eq!(p.text, self_contained);
    assert_eq!(p.keys_for(0, false).unwrap(), b"y\r");
    let p = prompt("prior unrelated work\n\n$ cargo test\nContinue? [y/N]");
    assert_eq!(p.text, "$ cargo test\nContinue? [y/N]");
    assert!(!p.same_question(&prompt("$ cargo build\nContinue? [y/N]")));
    let p = prompt("line1\nline2\nline3\nline4\nline5\nProceed? [y/N]");
    assert!(!p.text.contains("line1"));
    assert!(p.options.is_empty());
    assert_eq!(prompt("notes\nWaiting for input").text, "Waiting for input");
}

#[test]
fn short_confirmations_keep_the_actual_command_and_forget_older_history() {
    for question in [
        "Do you wish to proceed? [Y/n]",
        "Are you sure you want to continue? [Y/n]",
        "Would you like me to run this command? (yes/no)",
        "Should I go ahead? [y/N]",
        "是否确认要继续执行此操作？[y/N]",
    ] {
        let a = prompt(&format!("notes from earlier\n$ cargo test\n{question}"));
        let b = prompt(&format!("notes from earlier\n$ cargo build\n{question}"));
        assert_eq!(a.text, format!("$ cargo test\n{question}"), "{question}");
        assert!(!a.same_question(&b), "{question}");
        assert!(!a.options.is_empty(), "{question}");
    }
    let p = prompt("not part of request\n\nCompile package?\n› 1. Yes\n  2. No");
    assert_eq!(p.text, "Compile package?");
    assert_eq!(p.options, ["Yes", "No"]);
    let p = prompt("not part of request\nCompile package?\n› 1. Yes\n  2. No");
    assert_eq!(p.text, "Compile package?");
    let p = prompt("previous history\n$ cargo test\n\nProceed?\n› 1. Yes\n  2. No");
    assert!(p.text.contains("$ cargo test"));
    assert!(!p.text.contains("previous history"));
    assert!(!p.same_question(&prompt("$ cargo build\n\nProceed?\n› 1. Yes\n  2. No")));

    for screen in [
        "$ echo PERSONAL_HISTORY\nPERSONAL_HISTORY\nContinue? [Y/n]",
        "PS C:\\example> echo PERSONAL_HISTORY\nContinue? [Y/n]",
        "PERSONAL_HISTORY\n\nContinue? [Y/n]",
        "$ echo PERSONAL_HISTORY\nPERSONAL_HISTORY\n\nCompile package?\n› 1. Yes\n  2. No",
        "PERSONAL_HISTORY?\n\nCompile package?\n› 1. Yes\n  2. No",
        "$ echo PERSONAL_HISTORY\nCompile package?\n› 1. Yes\n  2. No",
        "PERSONAL_HISTORY\n  alpha\n  beta\n  1. Yes\n  2. No\nPress Enter to confirm",
    ] {
        let p = prompt(screen);
        assert!(!p.text.contains("PERSONAL_HISTORY"), "{screen}");
    }
}

#[test]
fn a_command_indented_like_an_unnumbered_answer_is_not_selectable() {
    let p = prompt("Allow command?\n  $ cargo test\n❯ Yes\n  No\nEnter to confirm");
    assert_eq!(p.options, ["Yes", "No"]);
    assert!(p.text.contains("$ cargo test"));
    let moved = prompt("Allow command?\n  $ cargo test\n  Yes\n❯ No\nEnter to confirm");
    assert!(p.same_question(&moved));
    assert_eq!(moved.keys_for(0, false).unwrap(), b"\x1b[A\r");
    let other = prompt("Allow command?\n  $ cargo build\n❯ Yes\n  No\nEnter to confirm");
    assert!(!p.same_question(&other));
}

#[test]
fn duplicate_labels_and_ambiguous_menus_only_notify() {
    for screen in [
        "Which project?\n› 1. package\n  2. package\nPress Enter to confirm",
        "Which project?\n› 1. Same   label\n  2. same label\nPress Enter to confirm",
        "Which project?\n❯ project-a\n  project-b\nEnter to confirm",
        "Allow command?\n  cargo test\n❯ Yes\n  No\nEnter to confirm",
        "Allow command?\n  Yes\n  No\nPress Enter to continue",
        "Allow command?\n  1. Yes\n  2. No\nPress Enter to proceed",
        "Which destination?\n  local\n  production\nPress Enter to confirm",
        "Which destination?\n  local\n  production\nPress Enter to continue",
        "Which destination?\n  local\n  production\nHit Return to continue",
        "请选择环境：\n  内部\n  外部\n请按回车确认",
        "Continue?\n› 1. A\n  2. B\nPress Enter to preview",
        "Continue?\n› 1. A\n  2. B\nPress Enter to add comments",
        "[y/N]",
        "Would you like to run the following command?\n› 1. Yes\n  2. No",
        "执行以下命令？[Y/n]",
        "Allow command?\n› 1. Yes\n  2. No\nSpace to toggle, Enter to confirm",
        "Allow changes in /work/…/file.txt? [Y/n]",
        "Allow command?\n› 1. Yes, allow ... for this session\n  2. No",
        "Confirm?\n› 1. Approve\n  2. No (disabled)\nEnter to confirm",
        "Continue?\n› 1. Yes\n  2. No\nEnter to edit the selected option",
    ] {
        let p = prompt(screen);
        assert!(p.options.is_empty(), "{screen}: {p:?}");
        assert!(p.keys_for(0, false).is_none());
    }
}

#[test]
fn private_confirmation_context_never_becomes_a_desktop_choice() {
    for screen in [
        "$ helper --passwd PRIVATE\nAre you sure you want to continue? [y/N]",
        "$ curl -H 'Authorization = PRIVATE'\nDo you wish to proceed? [y/N]",
        "$ helper --password PRIVATE\nIs it OK to proceed? [y/N]",
        "Confirm?\n› 1. Yes\u{200b}PRIVATE\n  2. No",
        "Settings\n.env\nPRIVATE\nApply changes? [y/N]",
        "Approve credential: PRIVATE? [y/N]",
    ] {
        let p = prompt(screen);
        assert!(p.options.is_empty(), "{screen}: {p:?}");
        assert!(!p.text.contains("PRIVATE"));
    }
}

#[test]
fn only_explicit_single_enter_can_send_a_carriage_return() {
    for screen in [
        "Ready.\nPress Enter to continue.",
        "准备完毕\n请按回车继续",
        "Hit return to continue",
    ] {
        let p = prompt(screen);
        assert_eq!(p.options, ["Enter"]);
        assert_eq!(p.keys_for(0, false).unwrap(), b"\r");
        assert_eq!(p.keys_for(1, false), None);
    }
    for screen in [
        "Permission required\n  Allow once    Allow always    Reject\n⇆ select  enter confirm  esc dismiss",
        "Continue?\n› 1. Yes\n  3. No\nPress Enter to confirm",
        "Allow?\n  1. Yes\n  2. No\nPress Enter to confirm",
        "Server settings changed\n\n  1. Restart server\n  2. Run without it\n› 3. Cancel",
        "Ok to proceed? (y)",
        "[Y] Yes  [A] Yes to All  [N] No  [?] Help (default is N):",
        "是否继续？（是/否）",
        "Select targets?\n❯ 1. [ ] A\n  2. [ ] B\nSpace to toggle · Enter to confirm",
        "☐ Pick\nWhich file?\n❯ 1. [ ] foo\n  2. Type something.\n────────────\n  3. Chat about this",
        "Press any key to continue . . .",
    ] {
        let p = prompt(screen);
        assert!(p.options.is_empty(), "{screen}");
        assert!(p.keys_for(0, true).is_none());
    }
}

#[test]
fn questions_and_waiting_are_notifications() {
    for screen in [
        "Which project should I use?",
        "请选择输入目录：",
        "需要我继续吗？",
        "• Which folder?\n\n› Ask Codex to do anything\n\n  ? for shortcuts",
    ] {
        let p = prompt(screen);
        assert_eq!(p.kind, Kind::Question, "{screen}");
        assert!(p.options.is_empty());
    }
    for screen in [
        "Waiting for user input...",
        "等待用户确认",
        "Awaiting approval",
        "• Awaiting approval\n\n› Ask Codex to do anything\n\n  ? for shortcuts",
        "正在等待确认\n\n❯\n  ? for shortcuts",
    ] {
        let p = prompt(screen);
        assert_eq!(p.kind, Kind::Waiting);
        assert!(p.options.is_empty());
    }
}

#[test]
fn ignores_history_commands_echoed_answers_and_composers() {
    for screen in [
        "",
        "   \n   ",
        "$ ",
        "❯ Continue? [Y/n]",
        "› why?",
        "› Awaiting approval\n\n› Ask Codex to do anything\n  ? for shortcuts",
        "• VERIFIED 已核验\n\n› Ask Codex to do anything\n  ? for shortcuts",
        "• 现在不需要确认。\n\n› Ask Codex to do anything\n  ? for shortcuts",
        "• No longer waiting for approval.\n\n› Ask Codex to do anything",
        "$ echo Continue? (y/n)",
        "PS C:\\src> echo Continue? [Y/n]",
        "me@host:~/project$ echo Continue? [y/n]",
        "Example: Continue? [Y/n]",
        "Continue? [Y/n] y",
        "Continue? (y/n)\nFinished.",
        "The documentation says: press enter to continue",
        "See example:\n\x60\x60\x60text\nProceed? [y/N]",
        "See example:\n~~~sh\nAllow?\n› 1. Yes\n  2. No",
        "A message with [Y/n] in the middle",
        "Question?\n› 1. yes\n  2. no\n\nAll done",
        "› first line\n  second line\n ? for shortcuts",
        "───────────\n❯ 1. a\n  2. b\n───────────\n ? for shortcuts",
        "❯ 1. Typed\n  2. list\n\n  GPT-6 · /src\n  ? for shortcuts",
        "❯ user message\n● All tests passed.\n─────────\n❯\n─────────\n  ? for shortcuts",
        "✻ Thinking… (1s · esc to interrupt)\n❯\n ? for shortcuts",
    ] {
        assert!(detect(&rows(screen)).is_none(), "{screen:?}");
    }
}

#[test]
fn shared_filter_recognizes_credentials_and_keeps_ordinary_text() {
    for s in [
        "sk-ant-test123",
        "api_key=private",
        "Authorization: Bearer abc",
        "ghp_abcdef",
        "github_pat_sample",
        "AIza12345",
        "ya29.example",
        "xoxb-sample",
        "url?key=abc",
        "密码：",
        "请输入动态令牌",
        "name\u{200e}",
        "\x1b[1m",
    ] {
        assert!(contains_sensitive_text(s), "{s:?}");
    }
    for s in ["task-review", "运行测试\ncargo test", "Allow Bash?", "sk-"] {
        assert!(!contains_sensitive_text(s), "{s:?}");
    }
}

#[test]
fn never_relay_credentials_control_characters_or_truncated_approvals() {
    for screen in [
        "Enter password:",
        "请输入验证码：",
        "Paste your API key:",
        "Enter passphrase for key '/home/a/.ssh/id':",
        "$ curl -H 'Authorization: Bearer TOPSECRET'\nContinue? [Y/n]",
        "Confirm?\n› 1. Yes\n  2. No\u{202e}TOPSECRET",
        "Allow writes to \u{fffd}.txt? [Y/n]",
        "TOPSECRET\u{1b}]52;\u{7}\nContinue? [y/N]",
    ] {
        let p = prompt(screen);
        assert!(p.options.is_empty(), "{screen:?}");
        assert!(!p.text.contains("TOPSECRET"));
        assert!(!p.text.contains("/home/a"));
        assert!(!p.text.chars().any(char::is_control));
    }
    let long = format!("{}\nContinue? [Y/n]", "字".repeat(1600));
    assert!(prompt(&long).options.is_empty());
}

#[test]
fn working_hint_beats_empty_composer_but_not_closed_history() {
    for status in [
        "✻ Thinking… (1s · esc to interrupt)",
        "• Working (5s • esc to interrupt)",
        "Analyzing… (esc to cancel, 4s)",
        "正在处理… (Esc 中断)",
    ] {
        let working = rows(&format!(
            "{status}\n❯\n ? for shortcuts\n{}",
            "\n".repeat(40)
        ));
        assert!(is_working(&working), "{status}");
        assert!(!is_idle_prompt(&working));
    }
    let done =
        rows("❯ Why esc to interrupt?\n● done\n────────────\n❯\n────────────\n ? for shortcuts");
    assert!(!is_working(&done));
    assert!(is_idle_prompt(&done));
    assert!(is_idle_prompt(&rows(
        "• done\n› Ask Codex to do anything\n ⏎ send   ⇧⏎ newline"
    )));
    assert!(!is_idle_prompt(&rows("› 1. Yes\n  2. No")));
}

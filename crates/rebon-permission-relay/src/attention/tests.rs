use std::sync::Barrier;

use serde_json::json;

use super::*;

fn confirmation(inbox: &Path) -> Ticket {
    Ticket::publish(
        inbox,
        "工作区 / 终端 1",
        "Codex",
        Kind::Confirm,
        "将修改以下文件\n配置.toml 🎯\n允许吗？",
        &["本次允许".into(), "拒绝".into()],
    )
    .unwrap()
}

#[test]
fn desktop_only_returns_one_number_for_the_original_question() {
    let home = tempfile::tempdir().unwrap();
    let inbox = home.path().join("inbox");
    assert!(pending(&inbox).is_empty());
    let mut ticket = confirmation(&inbox);
    let shown = ticket.notice().clone();
    assert_eq!(pending(&inbox), std::slice::from_ref(&shown));
    assert_eq!(ticket.poll().unwrap(), None);
    answer(&inbox, &shown, 1).unwrap();
    let response: serde_json::Value =
        read_json(&ticket.directory.join(RESPONSE), MAX_RESPONSE_BYTES).unwrap();
    assert_eq!(
        response,
        json!({"id":shown.id, "session":shown.session, "option":1})
    );
    assert!(pending(&inbox).is_empty());
    assert_eq!(
        answer(&inbox, &shown, 0).unwrap_err().kind(),
        ErrorKind::AlreadyExists
    );
    assert_eq!(ticket.poll().unwrap(), Some(1));
    assert_eq!(ticket.poll().unwrap(), None);
    assert_eq!(
        answer(&inbox, &shown, 0).unwrap_err().kind(),
        ErrorKind::NotFound
    );
    assert_eq!(fs::read_dir(inbox).unwrap().count(), 0);
}

#[test]
fn a_separate_process_can_answer_a_live_terminal() {
    // 第二个测试进程没有共享内存，也没有创建方的文件句柄。
    const FIXTURE: &str = "REBON_TEST_TERMINAL_ATTENTION_ID";
    if let Some(expected) = std::env::var_os(FIXTURE) {
        let inbox = std::env::current_dir().unwrap();
        let notices = pending(&inbox);
        assert_eq!(notices.len(), 1);
        let shown = &notices[0];
        assert_eq!(shown.id, expected.to_str().unwrap());
        assert_eq!(shown.session, "工作区 / 终端 1");
        assert_eq!(shown.options, ["本次允许", "拒绝"]);
        answer(&inbox, shown, 1).unwrap();
        return;
    }

    let inbox = tempfile::tempdir().unwrap();
    let mut ticket = confirmation(inbox.path());
    let child = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "attention::tests::a_separate_process_can_answer_a_live_terminal",
        ])
        .current_dir(inbox.path())
        .env(FIXTURE, &ticket.notice().id)
        .output()
        .unwrap();
    assert!(child.status.success(), "{child:?}");
    assert_eq!(ticket.poll().unwrap(), Some(1));
}

#[test]
fn simultaneous_desktops_cannot_overwrite_the_first_answer() {
    let inbox = tempfile::tempdir().unwrap();
    let mut ticket = confirmation(inbox.path());
    let start = Barrier::new(2);
    let reply = |index| {
        start.wait();
        answer(inbox.path(), ticket.notice(), index).map_err(|error| error.kind())
    };
    let results = std::thread::scope(|scope| {
        let left = scope.spawn(|| reply(0));
        let right = scope.spawn(|| reply(1));
        [left.join().unwrap(), right.join().unwrap()]
    });
    let winner = results.iter().position(Result::is_ok).unwrap();
    assert_eq!(results[1 - winner], Err(ErrorKind::AlreadyExists));
    assert_eq!(ticket.poll().unwrap(), Some(winner));
}

#[test]
fn concurrent_questions_keep_their_own_session_and_creation_order() {
    let inbox = tempfile::tempdir().unwrap();
    let first = confirmation(inbox.path());
    let mut second = Ticket::publish(
        inbox.path(),
        "会话二",
        "Claude",
        Kind::Choice,
        "选择方案",
        &["甲".into(), "乙".into()],
    )
    .unwrap();
    // 两个文件系统时间戳可以相同，显式指定一个更早的创建时间。
    let file = first.directory.join(REQUEST);
    let mut before: Published = read_json(&file, MAX_REQUEST_BYTES).unwrap();
    before.created_ns = 1;
    fs::write(file, serde_json::to_vec(&before).unwrap()).unwrap();
    assert_eq!(
        pending(inbox.path()),
        [first.notice().clone(), second.notice().clone()]
    );
    let stale = first.notice().clone();
    drop(first);
    let mut replacement = confirmation(inbox.path());
    assert_ne!(replacement.notice().id, stale.id);
    assert_eq!(
        answer(inbox.path(), &stale, 0).unwrap_err().kind(),
        ErrorKind::NotFound
    );
    answer(inbox.path(), second.notice(), 1).unwrap();
    assert_eq!(second.poll().unwrap(), Some(1));
    assert_eq!(replacement.poll().unwrap(), None);
    assert_eq!(pending(inbox.path()), [replacement.notice().clone()]);
}

#[test]
fn paused_or_dead_publishers_are_unreachable_even_with_files_left_behind() {
    let inbox = tempfile::tempdir().unwrap();
    let mut paused = confirmation(inbox.path());
    let mut gone = confirmation(inbox.path());
    gone.lease.take();
    paused.renewed = SystemTime::now() - EXPIRES_AFTER;
    paused
        .lease
        .as_ref()
        .unwrap()
        .set_modified(paused.renewed)
        .unwrap();
    assert!(pending(inbox.path()).is_empty());
    assert_eq!(
        answer(inbox.path(), paused.notice(), 1).unwrap_err().kind(),
        ErrorKind::TimedOut
    );
    assert_eq!(
        answer(inbox.path(), gone.notice(), 1).unwrap_err().kind(),
        ErrorKind::NotFound
    );
    assert_eq!(paused.poll().unwrap_err().kind(), ErrorKind::TimedOut);
    assert!(
        gone.directory.join(REQUEST).is_file(),
        "scanning never cleans another process's files"
    );
}

#[test]
fn polling_renews_a_live_notice_but_never_replays_an_expired_answer() {
    let inbox = tempfile::tempdir().unwrap();
    let mut ticket = confirmation(inbox.path());
    let past = SystemTime::now() - RENEW_AFTER;
    ticket.renewed = past;
    ticket.lease.as_ref().unwrap().set_modified(past).unwrap();
    assert_eq!(ticket.poll().unwrap(), None);
    assert!(
        ticket
            .lease
            .as_ref()
            .unwrap()
            .metadata()
            .unwrap()
            .modified()
            .unwrap()
            > past
    );
    answer(inbox.path(), ticket.notice(), 0).unwrap();
    ticket.renewed = SystemTime::now() - EXPIRES_AFTER;
    assert_eq!(ticket.poll().unwrap_err().kind(), ErrorKind::TimedOut);
    assert!(pending(inbox.path()).is_empty());
    assert_eq!(ticket.poll().unwrap(), None);
}

#[test]
fn unsafe_or_truncated_context_only_reports_a_notice() {
    let inbox = tempfile::tempdir().unwrap();
    let options = vec!["同意".to_string(), "拒绝".to_string()];
    for (kind, text, options) in [
        (
            Kind::Question,
            "允许\u{202e}危险命令\u{2069}？".into(),
            options.clone(),
        ),
        (Kind::Confirm, "\x1b[31m危险操作".into(), options.clone()),
        (Kind::Choice, "长🛠️".repeat(MAX_TEXT_BYTES), options.clone()),
        (Kind::Confirm, "执行 \u{fffd} 吗？".into(), options.clone()),
        (Kind::Waiting, "等待中".into(), options.clone()),
        (
            Kind::Choice,
            "选择".into(),
            vec!["项目".into(); MAX_OPTIONS + 1],
        ),
        (
            Kind::Choice,
            "选择".into(),
            vec!["长".repeat(MAX_OPTION_BYTES)],
        ),
        (Kind::Choice, "选择".into(), vec!["第一行\n第二行".into()]),
        (Kind::Choice, "选择".into(), vec!["\u{061c}隐藏".into()]),
        (Kind::Choice, "选择".into(), vec!["  ".into()]),
    ] {
        let ticket = Ticket::publish(inbox.path(), "s", "agent", kind, &text, &options).unwrap();
        let shown = ticket.notice();
        assert_eq!(pending(inbox.path()), std::slice::from_ref(shown));
        assert!(shown.options.is_empty());
        assert!(shown.text.len() <= MAX_TEXT_BYTES);
        assert!(!shown.text.chars().any(unsafe_char));
        assert_eq!(
            answer(inbox.path(), shown, 0).unwrap_err().kind(),
            ErrorKind::InvalidInput
        );
    }
}

#[test]
fn answer_checks_the_complete_notice_before_writing() {
    let inbox = tempfile::tempdir().unwrap();
    let mut ticket = confirmation(inbox.path());
    let notice = ticket.notice();
    let mut wrong = notice.clone();
    wrong.options.reverse();
    assert_eq!(
        answer(inbox.path(), &wrong, 0).unwrap_err().kind(),
        ErrorKind::InvalidData
    );
    wrong = notice.clone();
    wrong.session = "another".into();
    assert_eq!(
        answer(inbox.path(), &wrong, 0).unwrap_err().kind(),
        ErrorKind::InvalidData
    );
    wrong = notice.clone();
    wrong.text.push('?');
    assert_eq!(
        answer(inbox.path(), &wrong, 0).unwrap_err().kind(),
        ErrorKind::InvalidData
    );
    assert_eq!(
        answer(inbox.path(), notice, usize::MAX).unwrap_err().kind(),
        ErrorKind::InvalidInput
    );
    for bad in ["../other", "a/b", "C:\\work", ".", "a:b", ""] {
        wrong.id = bad.into();
        assert_eq!(
            answer(inbox.path(), &wrong, 0).unwrap_err().kind(),
            ErrorKind::InvalidInput
        );
    }
    assert_eq!(ticket.poll().unwrap(), None);
}

#[test]
fn malformed_input_foreign_ids_and_raw_key_data_never_become_choices() {
    let inbox = tempfile::tempdir().unwrap();
    for case in 0..6 {
        let mut ticket = confirmation(inbox.path());
        let notice = ticket.notice();
        let mut response = json!({"id":notice.id, "session":notice.session, "option":0});
        let bytes = match case {
            0 => b"not json".to_vec(),
            1 => vec![b' '; MAX_RESPONSE_BYTES as usize + 1],
            _ => {
                match case {
                    2 => response["id"] = json!("other"),
                    3 => response["session"] = json!("other"),
                    4 => response["option"] = json!(2),
                    _ => response["keys"] = json!("y\r"),
                }
                serde_json::to_vec(&response).unwrap()
            }
        };
        fs::write(ticket.directory.join(RESPONSE), bytes).unwrap();
        assert_eq!(ticket.poll().unwrap_err().kind(), ErrorKind::InvalidData);
        assert_eq!(ticket.poll().unwrap(), None);
    }
}

#[test]
fn tampered_oversized_or_incomplete_questions_are_not_actionable() {
    let inbox = tempfile::tempdir().unwrap();
    let mut ticket = confirmation(inbox.path());
    let request = ticket.directory.join(REQUEST);
    let mut changed: Published = read_json(&request, MAX_REQUEST_BYTES).unwrap();
    changed.notice.options.reverse();
    fs::write(&request, serde_json::to_vec(&changed).unwrap()).unwrap();
    answer(inbox.path(), &changed.notice, 0).unwrap();
    assert_eq!(ticket.poll().unwrap_err().kind(), ErrorKind::InvalidData);

    for bytes in [vec![b' '; MAX_REQUEST_BYTES as usize + 1], b"{".to_vec()] {
        let bad = confirmation(inbox.path());
        fs::write(bad.directory.join(REQUEST), bytes).unwrap();
        assert!(pending(inbox.path()).is_empty());
        assert!(answer(inbox.path(), bad.notice(), 1).is_err());
    }
}

#[cfg(unix)]
#[test]
fn tickets_are_user_private_and_scanning_ignores_symlinked_tickets() {
    use std::os::unix::fs::{symlink, PermissionsExt};
    let inbox = tempfile::tempdir().unwrap();
    let other = tempfile::tempdir().unwrap();
    let ticket = confirmation(inbox.path());
    symlink(&ticket.directory, other.path().join(&ticket.notice().id)).unwrap();
    assert!(pending(other.path()).is_empty());
    assert!(answer(other.path(), ticket.notice(), 0).is_err());
    answer(inbox.path(), ticket.notice(), 1).unwrap();
    for path in [
        ticket.directory.clone(),
        ticket.directory.join(REQUEST),
        ticket.directory.join(RESPONSE),
    ] {
        assert_eq!(path.metadata().unwrap().permissions().mode() & 0o077, 0);
    }
}

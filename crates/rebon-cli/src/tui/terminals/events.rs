//! 输入收集和按键分发分离。Windows 可能把一次粘贴拆成数千个普通键盘
//! 事件，必须等尾段到齐后再判断是否需要用户确认。

use std::collections::VecDeque;

use ratatui::crossterm::event::Event;

use super::FRAME;

/// 留出两端的括号粘贴控制序列，整段写入必须能放进 PTY 的单次输入队列。
pub(super) const MAX_PASTE_BYTES: usize = 2 * 1024 * 1024 - 12;

#[derive(Default)]
pub(super) struct Reader {
    #[cfg(windows)]
    console: crate::tui::runner::console_input_batch::TerminalInput,
    #[cfg(windows)]
    burst: burst::Collector,
}

impl Reader {
    pub(super) fn has_pending_input(&self) -> bool {
        #[cfg(windows)]
        {
            self.burst.pending.is_some()
        }
        #[cfg(not(windows))]
        {
            false
        }
    }

    pub(super) fn next_event(
        &mut self,
        stash: &mut VecDeque<Event>,
    ) -> anyhow::Result<Option<Event>> {
        #[cfg(windows)]
        {
            let console = &mut self.console;
            Ok(self
                .burst
                .next(stash, std::time::Instant::now, |out, timeout| {
                    console.refill(out, timeout)
                })?)
        }
        #[cfg(not(windows))]
        {
            use ratatui::crossterm::event;
            if let Some(event) = stash.pop_front() {
                return Ok(Some(event));
            }
            if event::poll(FRAME)? {
                Ok(Some(event::read()?))
            } else {
                Ok(None)
            }
        }
    }
}

#[cfg(any(windows, test))]
mod burst {
    use super::*;
    use std::io;
    use std::time::{Duration, Instant};

    use ratatui::crossterm::event::{KeyCode, KeyEventKind, KeyModifiers};

    // 与主输入框相同，ConPTY 可能在两段之间停顿超过 100ms。每帧最多
    // 等一个 FRAME，期间外层仍可收取 PTY 数据和其他会话的授权。
    const IDLE: Duration = Duration::from_millis(150);
    const MAX_EVENTS_PER_FRAME: usize = 16_384;
    const MIN_CHARS: usize = 8;

    #[derive(Default)]
    pub(super) struct Collector {
        pub(super) pending: Option<(String, Instant)>,
    }

    // Some(None) 是粘贴中不产生字符的按键抬起，None 则是明确的事件边界。
    fn paste_char(event: &Event) -> Option<Option<char>> {
        let Event::Key(key) = event else {
            return None;
        };
        let ch = match key.code {
            KeyCode::Char(c)
                if (key.modifiers - KeyModifiers::SHIFT).is_empty() && !c.is_control() =>
            {
                c
            }
            KeyCode::Tab if key.modifiers.is_empty() => '\t',
            KeyCode::Enter if (key.modifiers - KeyModifiers::CONTROL).is_empty() => '\n',
            _ => return None,
        };
        Some((key.kind != KeyEventKind::Release).then_some(ch))
    }

    impl Collector {
        pub(super) fn next(
            &mut self,
            stash: &mut VecDeque<Event>,
            now: impl Fn() -> Instant,
            mut refill: impl FnMut(&mut VecDeque<Event>, Duration) -> io::Result<()>,
        ) -> io::Result<Option<Event>> {
            if stash.is_empty() {
                refill(stash, FRAME)?;
            }
            if self.pending.is_none() {
                if !matches!(stash.front().and_then(paste_char), Some(Some(_))) {
                    return Ok(stash.pop_front());
                }
                // 不为普通输入再等一个计时器。只看已经到达的前缀，短命令
                // 如 n + Enter 仍按原始键位投递；首行很短的多行粘贴也能识别。
                let mut prefix = VecDeque::new();
                let mut count = 0;
                let mut newline = false;
                while prefix.len() < MIN_CHARS * 2 + 2 {
                    if stash.is_empty() {
                        refill(stash, Duration::ZERO)?;
                    }
                    let Some(ch) = stash.front().and_then(paste_char) else {
                        break;
                    };
                    let event = stash.pop_front().expect("the inspected event");
                    let pasted_enter =
                        matches!(&event, Event::Key(k) if k.modifiers == KeyModifiers::CONTROL);
                    prefix.push_back(event);
                    if let Some(ch) = ch {
                        count += 1;
                        if count >= MIN_CHARS || newline && ch != '\n' || pasted_enter && count > 1
                        {
                            self.pending = Some((String::new(), now()));
                            break;
                        }
                        newline |= ch == '\n';
                    }
                }
                for event in prefix.into_iter().rev() {
                    stash.push_front(event);
                }
                if self.pending.is_none() {
                    return Ok(stash.pop_front());
                }
            }

            let (text, last) = self.pending.as_mut().expect("active paste");
            for _ in 0..MAX_EVENTS_PER_FRAME {
                if stash.is_empty() {
                    refill(stash, Duration::ZERO)?;
                }
                let Some(event) = stash.front() else {
                    if now().saturating_duration_since(*last) < IDLE {
                        return Ok(None);
                    }
                    return Ok(self.finish());
                };
                if matches!(
                    event,
                    Event::Resize(..) | Event::FocusLost | Event::FocusGained
                ) {
                    return Ok(stash.pop_front());
                }
                let Some(ch) = paste_char(event) else {
                    // 边界键留在队首，下次只会按一次原始快捷键处理。
                    return Ok(self.finish());
                };
                stash.pop_front();
                if let Some(ch) = ch {
                    // 最多多保留一个完整码点作为超限信号。继续消耗后续
                    // 记录，不能把溢出内容中的 y、换行等变成独立按键。
                    if text.len() <= MAX_PASTE_BYTES {
                        text.push(ch);
                    }
                    *last = now();
                }
            }
            // 刚好用完一帧预算也可能只是某个完整分包的尾部。
            Ok(None)
        }

        fn finish(&mut self) -> Option<Event> {
            self.pending.take().map(|(text, _)| Event::Paste(text))
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use ratatui::crossterm::event::KeyEvent;

        fn press(ch: char) -> Event {
            let code = match ch {
                '\n' => KeyCode::Enter,
                '\t' => KeyCode::Tab,
                _ => KeyCode::Char(ch),
            };
            Event::Key(code.into())
        }

        fn event(
            collector: &mut Collector,
            queue: &mut VecDeque<Event>,
            now: Instant,
        ) -> Option<Event> {
            collector.next(queue, || now, |_, _| Ok(())).unwrap()
        }

        #[test]
        fn short_commands_and_shortcuts_stay_keys_without_extra_wait() {
            let now = Instant::now();
            let mut collector = Collector::default();
            let input = [
                press('n'),
                press('\n'),
                Event::Key(KeyCode::F(6).into()),
                Event::Key(KeyEvent::new(KeyCode::Char('v'), KeyModifiers::CONTROL)),
                Event::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::SHIFT)),
                Event::Key(KeyEvent::new(KeyCode::Char('共'), KeyModifiers::ALT)),
            ];
            let mut queue: VecDeque<_> = input.iter().cloned().collect();
            for expected in input {
                assert_eq!(
                    collector
                        .next(
                            &mut queue,
                            || now,
                            |_, duration| {
                                assert!(duration.is_zero());
                                Ok(())
                            }
                        )
                        .unwrap(),
                    Some(expected)
                );
            }
            assert!(collector.pending.is_none());
            assert!(queue.is_empty());
        }

        #[test]
        fn split_paste_never_promotes_its_trailing_y_and_enter_to_commands() {
            let mut collector = Collector::default();
            let mut queue = VecDeque::new();
            let mut now = Instant::now();
            for piece in ["a\nb", "你好\t", "e\u{301}👩‍💻", "\n", "y", "\n"] {
                queue.extend(piece.chars().map(press));
                assert_eq!(event(&mut collector, &mut queue, now), None);
                assert!(queue.is_empty());
                now += Duration::from_millis(110);
            }
            assert_eq!(event(&mut collector, &mut queue, now), None);
            assert_eq!(
                event(&mut collector, &mut queue, now + IDLE),
                Some(Event::Paste("a\nb你好\te\u{301}👩‍💻\ny\n".into()))
            );
            assert!(collector.pending.is_none());
        }

        #[test]
        fn tail_after_full_frame_and_resize_is_joined_before_the_real_shortcut() {
            let mut collector = Collector::default();
            let now = Instant::now();
            let mut queue = VecDeque::from(vec![press('同'); MAX_EVENTS_PER_FRAME]);
            assert_eq!(event(&mut collector, &mut queue, now), None);
            assert!(queue.is_empty());
            assert!(collector.pending.is_some());
            let resize = Event::Resize(72, 18);
            let key = Event::Key(KeyCode::F(6).into());
            queue.extend([resize.clone(), press('\n'), press('y'), key.clone()]);
            assert_eq!(event(&mut collector, &mut queue, now), Some(resize));
            assert_eq!(
                event(&mut collector, &mut queue, now),
                Some(Event::Paste(format!(
                    "{}\ny",
                    "同".repeat(MAX_EVENTS_PER_FRAME)
                )))
            );
            assert_eq!(event(&mut collector, &mut queue, now), Some(key));
            assert!(queue.is_empty());
        }

        #[test]
        fn oversized_paste_is_rejected_as_a_whole_including_late_records() {
            let now = Instant::now();
            let mut collector = Collector {
                pending: Some(("a".repeat(MAX_PASTE_BYTES), now)),
            };
            let mut queue = VecDeque::from([press('😃'), press('y'), press('\n')]);
            assert_eq!(event(&mut collector, &mut queue, now), None);
            assert!(queue.is_empty());
            let Some(Event::Paste(text)) = event(&mut collector, &mut queue, now + IDLE) else {
                panic!("oversized body must be delivered as one rejection");
            };
            assert_eq!(text.len(), MAX_PASTE_BYTES + 4);
            assert!(text.ends_with('😃'));
            assert!(collector.pending.is_none());
        }

        #[test]
        fn release_events_and_ctrl_enter_in_the_middle_do_not_end_a_paste() {
            let now = Instant::now();
            let mut collector = Collector::default();
            let mut queue = VecDeque::from([
                press('甲'),
                Event::Key(KeyEvent::new_with_kind(
                    KeyCode::Char('甲'),
                    KeyModifiers::NONE,
                    KeyEventKind::Release,
                )),
                Event::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::CONTROL)),
            ]);
            let mut refills = VecDeque::from([vec![press('乙'), press('y')], vec![]]);
            assert_eq!(
                collector
                    .next(
                        &mut queue,
                        || now,
                        |out, _| {
                            out.extend(refills.pop_front().unwrap());
                            Ok(())
                        }
                    )
                    .unwrap(),
                None
            );
            assert_eq!(
                event(&mut collector, &mut queue, now + IDLE),
                Some(Event::Paste("甲\n乙y".into()))
            );
        }
    }
}

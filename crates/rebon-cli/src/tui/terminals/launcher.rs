//! 启动器只拆分 argv。路径、中文和元字符按原样交给可执行程序。

use std::path::{Path, PathBuf};

use anyhow::{ensure, Context, Result};
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use unicode_segmentation::UnicodeSegmentation;

use super::{Command, Language};

pub(super) const PRESETS: [(&str, &str); 6] = [
    ("Rebon Code", "rebon"),
    ("Codex", "codex"),
    ("Claude Code", "claude"),
    ("Gemini CLI", "gemini"),
    ("OpenCode", "opencode"),
    (
        "Shell",
        if cfg!(windows) {
            "powershell.exe"
        } else {
            "/bin/sh"
        },
    ),
];

pub(super) fn command(program: &str, args: Vec<String>, cwd: PathBuf) -> Result<Command> {
    let program = if program == "rebon" {
        std::env::current_exe()?
            .into_os_string()
            .into_string()
            .map_err(|_| anyhow::anyhow!("Rebon path is not valid UTF-8"))?
    } else {
        program.to_owned()
    };
    Ok(Command { program, args, cwd })
}

#[derive(Default)]
pub(super) struct Field {
    pub text: String,
    pub cursor: usize,
}

impl Field {
    fn new(text: String) -> Self {
        Self {
            cursor: text.len(),
            text,
        }
    }

    pub fn insert(&mut self, value: &str) -> bool {
        if self.text.len().saturating_add(value.len()) > 32_768
            || value.chars().any(char::is_control)
        {
            return false;
        }
        self.text.insert_str(self.cursor, value);
        self.cursor += value.len();
        // 新插入的字符可能和右边的组合标记连成同一字素。
        self.cursor = self
            .text
            .grapheme_indices(true)
            .map(|(i, _)| i)
            .find(|&i| i >= self.cursor)
            .unwrap_or(self.text.len());
        true
    }

    fn edit(&mut self, key: KeyEvent) {
        let prev = self.text[..self.cursor]
            .grapheme_indices(true)
            .next_back()
            .map(|(i, _)| i)
            .unwrap_or(0);
        let next = self.cursor
            + self.text[self.cursor..]
                .graphemes(true)
                .next()
                .map_or(0, str::len);
        match key.code {
            KeyCode::Char('u') if key.modifiers == KeyModifiers::CONTROL => *self = Self::default(),
            KeyCode::Char(c) if (key.modifiers - KeyModifiers::SHIFT).is_empty() => {
                self.insert(c.encode_utf8(&mut [0; 4]));
            }
            KeyCode::Left => self.cursor = prev,
            KeyCode::Right => self.cursor = next,
            KeyCode::Home => self.cursor = 0,
            KeyCode::End => self.cursor = self.text.len(),
            KeyCode::Delete => {
                self.text.drain(self.cursor..next);
            }
            KeyCode::Backspace => {
                self.text.drain(prev..self.cursor);
                self.cursor = prev;
            }
            _ => {}
        }
    }
}

pub(super) struct Launcher {
    pub preset: usize,
    pub directory: bool,
    pub command: Field,
    pub cwd: Field,
}

impl Launcher {
    pub fn new(cwd: &Path) -> Self {
        Self {
            preset: 0,
            directory: false,
            command: Field::default(),
            cwd: Field::new(cwd.to_string_lossy().into_owned()),
        }
    }

    pub fn select(&mut self, i: usize) {
        self.preset = i;
        self.directory = false;
        self.command = Field::default();
    }

    pub fn field(&mut self) -> &mut Field {
        if self.directory {
            &mut self.cwd
        } else {
            &mut self.command
        }
    }

    pub fn key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Up => self.select((self.preset + PRESETS.len() - 1) % PRESETS.len()),
            KeyCode::Down => self.select((self.preset + 1) % PRESETS.len()),
            KeyCode::Tab | KeyCode::BackTab => self.directory = !self.directory,
            KeyCode::Right if !self.directory && self.command.text.is_empty() => {
                self.command = Field::new(format!("{} ", PRESETS[self.preset].1));
            }
            _ => self.field().edit(key),
        }
    }

    pub fn resolve(&self, root: &Path, lang: Language) -> Result<Command> {
        let text = self.command.text.trim();
        let line = if text.is_empty() {
            PRESETS[self.preset].1
        } else {
            text
        };
        let mut argv = split(line, lang)?.into_iter();
        let program = argv.next().filter(|arg| !arg.is_empty()).context(lang.t(
            "Enter a program",
            "请输入程序名",
            "プログラムを入力",
        ))?;
        let path = Path::new(&self.cwd.text);
        let cwd = if path.is_absolute() {
            path.to_owned()
        } else {
            root.join(path)
        };
        ensure!(
            cwd.is_dir(),
            "{}",
            lang.t(
                "Directory not found",
                "工作目录不存在",
                "ディレクトリが見つかりません"
            )
        );
        command(&program, argv.collect(), cwd)
    }
}

fn split(text: &str, lang: Language) -> Result<Vec<String>> {
    let mut args = Vec::new();
    let mut arg = String::new();
    let mut quoted = None;
    let mut started = false;
    let mut it = text.chars().peekable();
    while let Some(ch) = it.next() {
        if quoted == Some(ch) {
            quoted = None;
        } else if quoted.is_none() && matches!(ch, '"' | '\'') {
            quoted = Some(ch);
            started = true;
        } else if quoted.is_none() && ch.is_whitespace() {
            if started {
                args.push(std::mem::take(&mut arg));
                started = false;
            }
        } else {
            // 避免将 Windows 目录分隔符当成转义。仅在双引号内支持 \"。
            if ch == '\\' && quoted == Some('"') && it.peek() == Some(&'"') {
                arg.push(it.next().unwrap());
            } else {
                arg.push(ch);
            }
            started = true;
        }
    }
    ensure!(
        quoted.is_none(),
        "{}",
        lang.t("Unclosed quote", "引号未闭合", "引用符が閉じていません")
    );
    if started {
        args.push(arg);
    }
    Ok(args)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preserves_windows_paths_and_literal_argv_without_shell_expansion() {
        assert_eq!(
            split(
                r#""C:\工具 目录\agent.exe" --prompt '编译 & 运行' "" $HOME %PATH% |"#,
                Language::En
            )
            .unwrap(),
            [
                r"C:\工具 目录\agent.exe",
                "--prompt",
                "编译 & 运行",
                "",
                "$HOME",
                "%PATH%",
                "|"
            ]
        );
        assert!(split("claude 'missing", Language::En).is_err());
    }

    #[test]
    fn field_edits_never_split_combining_sequences() {
        let mut field = Field::new("文👩‍💻e\u{301}".into());
        field.edit(KeyCode::Left.into());
        field.edit(KeyCode::Backspace.into());
        assert_eq!(field.text, "文e\u{301}");
        field.edit(KeyCode::Delete.into());
        assert_eq!(field.text, "文");
        field.insert("hidden\rcommand");
        assert_eq!(field.text, "文");
    }
}

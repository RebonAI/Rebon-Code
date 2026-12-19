//! Read-only browser for configured MCP servers and loaded tools.
//!
//! Drawn over an [`McpStatusSnapshot`] either way: the host's own, or the
//! one a mirrored session's owner last sent.

use std::path::{Path, PathBuf};

use rebon_dialog::model::{
    DialogAction, DialogKey, DialogModel, DialogOutcome, KeyPress, OutlineRow, OutlineView,
    RowTone, ViewSpec,
};
use rebon_session_host::McpStatusSnapshot;

use crate::tui::wiring::TuiEngineSession;

pub const DIALOG_ID: &str = "mcp";
pub const ACTION_OPEN_CONFIG: &str = "open-config";

const TITLE: &str = "MCP";

#[derive(Debug, Clone, PartialEq, Eq)]
struct ServerRow {
    name: String,
    transport: String,
    source: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ToolRow {
    name: String,
    tokens: usize,
}

#[derive(Debug, Clone)]
pub struct McpDialogState {
    servers: Vec<ServerRow>,
    tools: Vec<ToolRow>,
    load_status: String,
    warnings: Vec<String>,
    warnings_expanded: bool,
    selected: usize,
    default_config_path: PathBuf,
}

impl McpDialogState {
    pub fn open(session: &TuiEngineSession) -> Self {
        let snapshot = crate::mcp_status::owner_mcp_snapshot(session)
            .unwrap_or_else(crate::mcp_status::not_hosted_here);
        Self::from_snapshot(&snapshot, PathBuf::from(&session.cwd))
    }

    /// The browser over what the session's owner reports, for a terminal
    /// that mirrors a session rather than hosting it.
    pub fn from_owner_snapshot(snapshot: &McpStatusSnapshot, cwd: &Path) -> Self {
        Self::from_snapshot(snapshot, cwd.to_path_buf())
    }

    fn from_snapshot(snapshot: &McpStatusSnapshot, cwd: PathBuf) -> Self {
        // A failed load is the first thing to read under "Warnings".
        let mut warnings: Vec<String> = snapshot.error.iter().cloned().collect();
        warnings.extend(snapshot.warnings.iter().cloned());
        Self {
            servers: snapshot
                .servers
                .iter()
                .map(|server| ServerRow {
                    name: server.name.clone(),
                    transport: server.transport.clone(),
                    source: server.source.clone(),
                })
                .collect(),
            tools: snapshot
                .tools
                .iter()
                .map(|tool| ToolRow {
                    name: tool.name.clone(),
                    tokens: tool.tokens as usize,
                })
                .collect(),
            load_status: snapshot.loader.clone(),
            warnings,
            warnings_expanded: false,
            selected: 0,
            default_config_path: cwd.join(".mcp.json"),
        }
    }

    fn build_rows(&self) -> Vec<OutlineRow> {
        let mut rows = vec![OutlineRow {
            text: format!("Servers ({})", self.servers.len()),
            tone: RowTone::Strong,
        }];
        if self.servers.is_empty() {
            rows.push(OutlineRow::dim("  none configured"));
        }
        for (index, server) in self.servers.iter().enumerate() {
            rows.push(OutlineRow::normal(format!(
                "{} {} [{}]",
                marker(self.selected == index),
                server.name,
                server.transport
            )));
            rows.push(OutlineRow::dim(format!("    source: {}", server.source)));
        }
        rows.push(OutlineRow {
            text: format!(
                "Warnings ({}) [{}]",
                self.warnings.len(),
                if self.warnings_expanded {
                    "expanded"
                } else {
                    "collapsed"
                }
            ),
            tone: RowTone::Strong,
        });
        if self.warnings_expanded {
            if self.warnings.is_empty() {
                rows.push(OutlineRow::dim("  none"));
            } else {
                rows.extend(
                    self.warnings
                        .iter()
                        .map(|warning| OutlineRow::dim(format!("  - {warning}"))),
                );
            }
        }
        rows.push(OutlineRow {
            text: format!("Loaded tools ({})", self.tools.len()),
            tone: RowTone::Strong,
        });
        for (tool_offset, tool) in self.tools.iter().enumerate() {
            let index = self.servers.len() + tool_offset;
            rows.push(OutlineRow::normal(format!(
                "{} {} (~{} tokens)",
                marker(self.selected == index),
                tool.name,
                tool.tokens
            )));
        }
        let action_index = self.row_count() - 1;
        rows.push(OutlineRow::normal(format!(
            "{} Open MCP config file",
            marker(self.selected == action_index)
        )));
        rows
    }

    fn row_count(&self) -> usize {
        self.servers.len() + self.tools.len() + 1
    }

    /// Position of a selectable entry inside [`Self::build_rows`]. Selection
    /// indices only count servers, tools and the trailing action, while the
    /// rendered list also carries section headings, a `source:` line per
    /// server and the expanded warnings, so the two are not interchangeable.
    fn rendered_row(&self, selection: usize) -> usize {
        let servers_heading = 1 + usize::from(self.servers.is_empty());
        if selection < self.servers.len() {
            return servers_heading + selection * 2;
        }
        let warnings_block = 1 + if self.warnings_expanded {
            self.warnings.len().max(1)
        } else {
            0
        };
        let tools_heading = 1;
        servers_heading
            + self.servers.len() * 2
            + warnings_block
            + tools_heading
            + (selection - self.servers.len())
    }

    fn config_path_for_server(&self, server_index: usize) -> PathBuf {
        self.servers
            .get(server_index)
            .map(|server| PathBuf::from(&server.source))
            .filter(|path| path.is_file())
            .unwrap_or_else(|| self.default_config_path.clone())
    }
}

impl DialogModel for McpDialogState {
    rebon_dialog::dialog_plumbing!();

    fn id(&self) -> &'static str {
        DIALOG_ID
    }

    fn on_key(&mut self, press: KeyPress) -> DialogOutcome {
        match press.key {
            DialogKey::Escape => DialogOutcome::Close,
            DialogKey::Up => {
                self.selected = self.selected.saturating_sub(1);
                DialogOutcome::None
            }
            DialogKey::Down => {
                self.selected = self.selected.saturating_add(1).min(self.row_count() - 1);
                DialogOutcome::None
            }
            DialogKey::PageUp => {
                self.selected = self.selected.saturating_sub(8);
                DialogOutcome::None
            }
            DialogKey::PageDown => {
                self.selected = self.selected.saturating_add(8).min(self.row_count() - 1);
                DialogOutcome::None
            }
            DialogKey::Home => {
                self.selected = 0;
                DialogOutcome::None
            }
            DialogKey::End => {
                self.selected = self.row_count() - 1;
                DialogOutcome::None
            }
            DialogKey::Char {
                value: 'w',
                plain: true,
            } => {
                self.warnings_expanded = !self.warnings_expanded;
                DialogOutcome::None
            }
            DialogKey::Enter if self.selected < self.servers.len() => {
                let path = self.config_path_for_server(self.selected);
                DialogOutcome::Action(DialogAction::staying(
                    DIALOG_ID,
                    ACTION_OPEN_CONFIG,
                    path.to_string_lossy().into_owned(),
                ))
            }
            DialogKey::Enter if self.selected + 1 == self.row_count() => {
                DialogOutcome::Action(DialogAction::staying(
                    DIALOG_ID,
                    ACTION_OPEN_CONFIG,
                    self.default_config_path.to_string_lossy().into_owned(),
                ))
            }
            _ => DialogOutcome::None,
        }
    }

    fn view(&self) -> ViewSpec {
        ViewSpec::Outline(OutlineView {
            title: format!(" {TITLE} · {} ", self.load_status),
            rows: self.build_rows(),
            selected: Some(self.rendered_row(self.selected)),
            scroll: None,
            footer: "Up/Down select · w warnings · Enter open config · Esc close".into(),
            empty_text: None,
        })
    }
}

fn marker(selected: bool) -> &'static str {
    if selected {
        ">"
    } else {
        " "
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::backend::TestBackend;
    use ratatui::Terminal;
    use rebon_dialog::host::DialogStack;

    fn rendered_text(dialog: &McpDialogState, width: u16, height: u16) -> String {
        let mut stack = DialogStack::default();
        stack.push(dialog.clone());
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal
            .draw(|frame| {
                let _ = rebon_tui::dialog_view::render_top_view(&stack, frame, frame.area());
            })
            .unwrap();
        terminal
            .backend()
            .buffer()
            .content
            .iter()
            .map(|cell| cell.symbol())
            .collect()
    }

    fn state() -> McpDialogState {
        McpDialogState {
            servers: vec![ServerRow {
                name: "local".into(),
                transport: "stdio".into(),
                source: "env".into(),
            }],
            tools: vec![ToolRow {
                name: "mcp__local__read".into(),
                tokens: 12,
            }],
            load_status: "ready".into(),
            warnings: vec!["slow handshake".into()],
            warnings_expanded: false,
            selected: 0,
            default_config_path: PathBuf::from(".mcp.json"),
        }
    }

    #[test]
    fn navigation_clamps_to_selectable_rows() {
        let mut dialog = state();
        dialog.on_key(DialogKey::End.into());
        assert_eq!(dialog.selected, 2);
        dialog.on_key(DialogKey::Down.into());
        assert_eq!(dialog.selected, 2);
    }

    #[test]
    fn warning_toggle_is_read_only() {
        let mut dialog = state();
        assert_eq!(
            dialog.on_key(DialogKey::plain('w').into()),
            DialogOutcome::None
        );
        assert!(dialog.warnings_expanded);
    }

    #[test]
    fn enter_opens_server_source_or_default_action() {
        let mut dialog = state();
        assert_eq!(
            dialog.on_key(DialogKey::Enter.into()),
            DialogOutcome::Action(DialogAction::staying(
                DIALOG_ID,
                ACTION_OPEN_CONFIG,
                ".mcp.json",
            ))
        );
        dialog.selected = dialog.row_count() - 1;
        assert_eq!(
            dialog.on_key(DialogKey::Enter.into()),
            DialogOutcome::Action(DialogAction::staying(
                DIALOG_ID,
                ACTION_OPEN_CONFIG,
                ".mcp.json",
            ))
        );
    }

    #[test]
    fn control_chords_do_not_trigger_letter_shortcuts() {
        let mut dialog = state();
        dialog.on_key(
            DialogKey::Char {
                value: 'w',
                plain: false,
            }
            .into(),
        );
        assert!(!dialog.warnings_expanded);
    }

    #[test]
    fn last_row_scrolls_into_view_past_headings_and_expanded_warnings() {
        let mut dialog = state();
        dialog.servers = (0..3)
            .map(|index| ServerRow {
                name: format!("server-{index}"),
                transport: "stdio".into(),
                source: format!("source-{index}"),
            })
            .collect();
        dialog.tools = (0..2)
            .map(|index| ToolRow {
                name: format!("mcp__local__tool-{index}"),
                tokens: 10,
            })
            .collect();
        dialog.warnings = vec!["first".into(), "second".into()];
        dialog.warnings_expanded = true;
        dialog.on_key(DialogKey::End.into());

        assert!(rendered_text(&dialog, 60, 8).contains("Open MCP config file"));
    }

    #[test]
    fn escape_closes() {
        assert_eq!(
            state().on_key(DialogKey::Escape.into()),
            DialogOutcome::Close
        );
    }
}

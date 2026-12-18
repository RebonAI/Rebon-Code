//! # rebon-shell
//!
//! Pure shell-presentation helpers: everything needed to decide *what* a shell
//! command's rows should say, expressed as plain owned data with no IO, no
//! terminal handle and no dependency on any other `rebon-*` crate.

#![deny(missing_docs)]

mod bash_tool_result_message;
mod expand_shell_output;
mod output_line;
pub mod shell_time_display;

pub use bash_tool_result_message::{
    BashToolResultBlock, BashToolResultDisplay, BashToolResultInput, EMPTY_OUTPUT_PLACEHOLDER,
    IMAGE_PLACEHOLDER, ParsedBashToolResult, parse_bash_tool_result_json,
    project_bash_tool_result_message,
};
pub use expand_shell_output::ExpandShellOutputContextValue;
pub use output_line::{OutputLineDisplay, OutputTone, create_hyperlink};
pub use shell_time_display::{DurationFormatOptions, ShellTimeDisplay, format_duration};

#[cfg(test)]
mod compatibility {
    #[test]
    fn no_rebon_deps_in_cargo_toml() {
        let cargo = include_str!("../Cargo.toml");
        for line in cargo.lines() {
            let trimmed = line.trim();
            if trimmed.starts_with('#') {
                continue;
            }
            assert!(
                !trimmed.starts_with("rebon-"),
                "rebon-shell must stay dep-free of other rebon crates; found: {line}"
            );
        }
    }
}

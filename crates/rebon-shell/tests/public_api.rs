//! Integration coverage for the published crate-root surface.

use rebon_shell::{
    BashToolResultBlock, BashToolResultDisplay, BashToolResultInput, DurationFormatOptions,
    EMPTY_OUTPUT_PLACEHOLDER, ExpandShellOutputContextValue, IMAGE_PLACEHOLDER, OutputLineDisplay,
    OutputTone, ParsedBashToolResult, ShellTimeDisplay, create_hyperlink, format_duration,
    parse_bash_tool_result_json, project_bash_tool_result_message,
};

#[test]
fn hyperlink_and_duration_surface_is_reachable() {
    assert_eq!(
        create_hyperlink("https://a.com", None, false),
        "https://a.com"
    );
    assert_eq!(
        format_duration(
            3_600_000,
            DurationFormatOptions {
                hide_trailing_zeros: true,
                most_significant_only: false,
            }
        ),
        "1h"
    );
}

#[test]
fn bash_result_surface_is_reachable() {
    let parsed: ParsedBashToolResult =
        parse_bash_tool_result_json("{\"stdout\":\"ok\"}").expect("parses");
    assert_eq!(parsed.stdout, "ok");
    assert!(parse_bash_tool_result_json("{}").is_none());

    let input = BashToolResultInput {
        stdout: "ok".to_string(),
        stderr: "bad".to_string(),
        is_image: false,
        return_code_interpretation: None,
        no_output_expected: false,
        background_task_id: None,
        timeout_ms: Some(60_000),
        verbose: false,
        supports_hyperlinks: true,
        terminal_columns: 80,
        in_virtual_list: false,
        expand_shell_output: ExpandShellOutputContextValue::from_bool(false),
    };
    let display: BashToolResultDisplay = project_bash_tool_result_message(&input);
    assert!(matches!(
        display.blocks[0],
        BashToolResultBlock::Stdout(OutputLineDisplay {
            tone: OutputTone::Neutral,
            ..
        })
    ));
    assert!(matches!(
        display.blocks[1],
        BashToolResultBlock::Stderr(OutputLineDisplay {
            tone: OutputTone::Error,
            ..
        })
    ));
    assert!(matches!(
        display.blocks[2],
        BashToolResultBlock::TimeoutDisplay(ShellTimeDisplay { .. })
    ));
    assert_eq!(EMPTY_OUTPUT_PLACEHOLDER, "(No output)");
    assert_eq!(IMAGE_PLACEHOLDER, "[Image data detected and sent to Rebon]");
}

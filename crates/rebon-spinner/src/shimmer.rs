//! Shimmer sweep speeds for spinner modes.

/// The spinner mode. Determines glimmer sweep speed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpinnerMode {
    /// Sending a request to the API. Forward sweep at 50ms.
    Requesting,
    /// Receiving a response. Reverse sweep at 200ms.
    Responding,
    /// Calling a tool. Reverse sweep at 200ms.
    ToolUse,
    /// Streaming tool input. Reverse sweep at 200ms.
    ToolInput,
    /// Thinking (extended-thinking blocks). Reverse sweep at 200ms.
    Thinking,
}

const REQUESTING_GLIMMER_SPEED_MS: u64 = 50;
const TOOL_USE_GLIMMER_SPEED_MS: u64 = 200;

/// The sweep speed for `mode`: forward speed in requesting mode,
/// reverse speed otherwise.
pub fn glimmer_speed_for_mode(mode: SpinnerMode) -> u64 {
    match mode {
        SpinnerMode::Requesting => REQUESTING_GLIMMER_SPEED_MS,
        _ => TOOL_USE_GLIMMER_SPEED_MS,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn glimmer_speed_requesting_is_fifty() {
        assert_eq!(glimmer_speed_for_mode(SpinnerMode::Requesting), 50);
    }

    #[test]
    fn glimmer_speed_other_modes_are_two_hundred() {
        for m in [
            SpinnerMode::Responding,
            SpinnerMode::ToolUse,
            SpinnerMode::ToolInput,
            SpinnerMode::Thinking,
        ] {
            assert_eq!(glimmer_speed_for_mode(m), 200);
        }
    }
}

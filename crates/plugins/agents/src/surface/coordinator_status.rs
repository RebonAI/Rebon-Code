//! Duration formatter shared with the terminal agent switcher.

/// Format a duration as `H:MM:SS`, or `M:SS` if under an hour.
pub fn format_duration_short(ms: u64) -> String {
    let total_seconds = ms / 1000;
    let hours = total_seconds / 3600;
    let minutes = (total_seconds % 3600) / 60;
    let seconds = total_seconds % 60;
    if hours > 0 {
        format!("{}:{:02}:{:02}", hours, minutes, seconds)
    } else {
        format!("{}:{:02}", minutes, seconds)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn format_duration_short_minutes_and_hours() {
        assert_eq!(format_duration_short(0), "0:00");
        assert_eq!(format_duration_short(65_000), "1:05");
        assert_eq!(format_duration_short(3_661_000), "1:01:01");
    }
}

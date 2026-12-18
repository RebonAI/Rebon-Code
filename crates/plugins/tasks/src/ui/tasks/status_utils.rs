//! Pure semantic status-color helper for task detail views.

use crate::ui::tasks::common::{SemanticColor, TaskStatus};

/// State flags passed to [`task_status_color`].
#[derive(Debug, Clone, Copy, Default)]
pub struct StatusFlags {
    /// Task is running but currently between activities.
    pub is_idle: bool,
    /// Task is paused waiting for plan approval.
    pub awaiting_approval: bool,
    /// Task encountered an error (overrides everything).
    pub has_error: bool,
    /// Task is being shut down gracefully.
    pub shutdown_requested: bool,
}

/// Pick the semantic color for a task.
pub fn task_status_color(status: TaskStatus, flags: StatusFlags) -> SemanticColor {
    if flags.has_error {
        return SemanticColor::Error;
    }
    if flags.awaiting_approval {
        return SemanticColor::Warning;
    }
    if flags.shutdown_requested {
        return SemanticColor::Warning;
    }
    if flags.is_idle {
        return SemanticColor::Background;
    }
    match status {
        TaskStatus::Completed => SemanticColor::Success,
        TaskStatus::Failed => SemanticColor::Error,
        TaskStatus::Killed => SemanticColor::Warning,
        _ => SemanticColor::Background,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_color_precedence() {
        let base = StatusFlags::default();
        assert_eq!(
            task_status_color(TaskStatus::Completed, base),
            SemanticColor::Success
        );
        assert_eq!(
            task_status_color(TaskStatus::Failed, base),
            SemanticColor::Error
        );
        assert_eq!(
            task_status_color(TaskStatus::Killed, base),
            SemanticColor::Warning
        );
        assert_eq!(
            task_status_color(
                TaskStatus::Completed,
                StatusFlags {
                    has_error: true,
                    ..base
                }
            ),
            SemanticColor::Error
        );
        assert_eq!(
            task_status_color(
                TaskStatus::Running,
                StatusFlags {
                    awaiting_approval: true,
                    ..base
                }
            ),
            SemanticColor::Warning
        );
    }
}

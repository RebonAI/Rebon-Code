//! Mailbox message models for task coordination.
//!
//! Defines shutdown requests, task assignments, and user-visible summaries
//! for teammate message flows.

/// Parsed shutdown request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShutdownRequestMessage {
    /// Sender.
    pub from: String,
    /// Optional reason.
    pub reason: Option<String>,
}

/// Parsed shutdown rejected response.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShutdownRejectedMessage {
    /// Sender.
    pub from: String,
    /// Rejection reason.
    pub reason: String,
}

/// Parsed task assignment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskAssignmentMessage {
    /// Task id.
    pub task_id: String,
    /// Assigner.
    pub assigned_by: String,
    /// Subject.
    pub subject: String,
    /// Optional description.
    pub description: Option<String>,
}

/// `<n> team memory` / `<n> team memories` paired with that count, or
/// `None` when nothing was saved.
pub fn team_mem_saved_part(team_count: usize) -> Option<(String, usize)> {
    if team_count == 0 {
        return None;
    }
    Some((
        format!(
            "{team_count} team {}",
            if team_count == 1 {
                "memory"
            } else {
                "memories"
            }
        ),
        team_count,
    ))
}

/// One-line shutdown summary: the request when there is one, otherwise the
/// approver, otherwise the rejection.
pub fn get_shutdown_message_summary(
    request: Option<&ShutdownRequestMessage>,
    approved_from: Option<&str>,
    rejected: Option<&ShutdownRejectedMessage>,
) -> Option<String> {
    if let Some(request) = request {
        return Some(format!(
            "[Shutdown Request from {}]{}",
            request.from,
            request
                .reason
                .as_ref()
                .map(|r| format!(" {r}"))
                .unwrap_or_default()
        ));
    }
    if let Some(from) = approved_from {
        return Some(format!("[Shutdown Approved] {from} is now exiting"));
    }
    rejected.map(|r| format!("[Shutdown Rejected] {}: {}", r.from, r.reason))
}

/// One-line task-assignment summary: `[Task Assigned] #<task id> - <subject>`.
pub fn get_task_assignment_summary(assignment: &TaskAssignmentMessage) -> String {
    format!(
        "[Task Assigned] #{} - {}",
        assignment.task_id, assignment.subject
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn team_mem_saved_part_zero_hides() {
        assert_eq!(team_mem_saved_part(0), None);
        assert_eq!(
            team_mem_saved_part(2),
            Some(("2 team memories".to_string(), 2))
        );
    }

    #[test]
    fn shutdown_summary_prioritizes_request_then_approved_then_rejected() {
        let request = ShutdownRequestMessage {
            from: "alice".into(),
            reason: Some("idle".into()),
        };
        assert_eq!(
            get_shutdown_message_summary(Some(&request), Some("bob"), None).as_deref(),
            Some("[Shutdown Request from alice] idle")
        );
        assert_eq!(
            get_shutdown_message_summary(None, Some("bob"), None).as_deref(),
            Some("[Shutdown Approved] bob is now exiting")
        );
    }

    #[test]
    fn task_assignment_summary_has_expected_shape() {
        let assignment = TaskAssignmentMessage {
            task_id: "7".into(),
            assigned_by: "alice".into(),
            subject: "Fix bug".into(),
            description: None,
        };
        assert_eq!(
            get_task_assignment_summary(&assignment),
            "[Task Assigned] #7 - Fix bug"
        );
    }
}

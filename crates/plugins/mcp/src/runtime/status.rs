//! MCP server connection status enum.

/// The current status of an MCP server connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum McpServerStatus {
    /// Dispatched but not yet resolved. May be a fresh connect or
    /// a reconnect attempt.
    Pending,
    /// Connected — tools / prompts / resources are callable.
    Connected,
    /// The last handshake attempt failed. Terminal until the user
    /// triggers a reconnect.
    Failed,
    /// The server returned an auth challenge. The consumer should
    /// show the Authenticate menu.
    NeedsAuth,
    /// User / config explicitly disabled the server. No handshake
    /// is running.
    Disabled,
}

impl McpServerStatus {
    /// The wire string — used in the serialized `type` field.
    pub fn as_str(&self) -> &'static str {
        match self {
            McpServerStatus::Pending => "pending",
            McpServerStatus::Connected => "connected",
            McpServerStatus::Failed => "failed",
            McpServerStatus::NeedsAuth => "needs-auth",
            McpServerStatus::Disabled => "disabled",
        }
    }

    /// Parse a wire string back into the enum.
    pub fn from_str(s: &str) -> Option<McpServerStatus> {
        match s {
            "pending" => Some(McpServerStatus::Pending),
            "connected" => Some(McpServerStatus::Connected),
            "failed" => Some(McpServerStatus::Failed),
            "needs-auth" => Some(McpServerStatus::NeedsAuth),
            "disabled" => Some(McpServerStatus::Disabled),
            _ => None,
        }
    }

    /// All five variants in persisted declaration order.
    pub const ALL: [McpServerStatus; 5] = [
        McpServerStatus::Pending,
        McpServerStatus::Connected,
        McpServerStatus::Failed,
        McpServerStatus::NeedsAuth,
        McpServerStatus::Disabled,
    ];
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_round_trips_wire_strings() {
        for status in McpServerStatus::ALL {
            assert_eq!(McpServerStatus::from_str(status.as_str()), Some(status));
        }
        assert_eq!(McpServerStatus::from_str("unknown"), None);
    }
}

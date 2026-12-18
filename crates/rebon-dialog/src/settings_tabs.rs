//! Settings tab identifiers.

/// Which settings tab a pane is showing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TabId {
    /// Read-only facts about the session and the build.
    Status,
    /// The editable option rows.
    Config,
    /// Cost and rate-limit reporting.
    Usage,
    /// The Gates tab, which this build does not register.
    Gates,
}

impl TabId {
    /// The tab's name as it is written down and compared.
    pub fn as_wire(&self) -> &'static str {
        match self {
            TabId::Status => "Status",
            TabId::Config => "Config",
            TabId::Usage => "Usage",
            TabId::Gates => "Gates",
        }
    }
}

/// The default three-tab list. Pinned by tests.
pub const BUILT_IN_TABS: [TabId; 3] = [TabId::Status, TabId::Config, TabId::Usage];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn built_in_tabs_order_is_pinned() {
        assert_eq!(BUILT_IN_TABS, [TabId::Status, TabId::Config, TabId::Usage]);
        assert_eq!(TabId::Status.as_wire(), "Status");
        assert_eq!(TabId::Config.as_wire(), "Config");
        assert_eq!(TabId::Usage.as_wire(), "Usage");
        assert_eq!(TabId::Gates.as_wire(), "Gates");
    }
}

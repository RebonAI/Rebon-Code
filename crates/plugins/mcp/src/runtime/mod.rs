//! MCP server connection status and channel allowlist/gating logic.

pub mod channel;
pub mod status;

pub use channel::{
    CHANNEL_CAPABILITY, CHANNEL_NOTIFICATION_METHOD, CHANNEL_PERMISSION_CAPABILITY,
    CHANNEL_PERMISSION_METHOD, CHANNEL_PERMISSION_REQUEST_METHOD, CHANNEL_TAG,
    ChannelAllowlistEntry, ChannelCapabilities, ChannelEntry, ChannelEntryParseError,
    ChannelGateContext, ChannelGateResult, ChannelMessage, ChannelPermissionCallbacks,
    ChannelPermissionRequestParams, ChannelPermissionResponse, ChannelSkipKind,
    EffectiveAllowlistSource, ID_ALPHABET, MAX_PREVIEW_CHARS, ParsedPermissionReply,
    PermissionBehavior, SubscriptionType, effective_channel_allowlist, escape_xml_attr,
    find_channel_entry, gate_channel_server, is_safe_meta_key, parse_channel_entries,
    parse_channel_entry, parse_permission_reply, short_request_id, truncate_for_preview,
    wrap_channel_message,
};
pub use status::McpServerStatus;

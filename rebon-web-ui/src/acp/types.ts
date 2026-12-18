/* Wire types for the Agent Client Protocol as `rebon serve` speaks it, plus
 * the `/api/*` reads the server adds beside it.
 *
 * The ACP half is **generated** — `./types.generated` comes out of
 * `crates/rebon-proto` and `crates/rebon-types` by way of
 * `cargo run -p rebon-schema-gen`, and a Rust test fails while the checked-in
 * file disagrees with the Rust definitions. This file re-exports it under the
 * one import path the page has always used, so nothing else has to know.
 *
 * What stays hand-written here is what generation cannot reach, and each part
 * says which:
 *
 * - **This client's leniency.** `SessionUpdate` below is deliberately wider
 *   than the wire: an update this build has never heard of still typechecks,
 *   and the field spellings an older server sent are still accepted. That is
 *   the page's forward-compatibility policy, not the protocol's shape.
 * - **One `/api/*` read.** `CommandsResponse` alone: its array carries two
 *   shapes and the page narrows to the one it renders. Every other `/api/*`
 *   response has a Rust type in `rebon_proto::web_api` and is generated with
 *   the rest, so it is not on this list any more.
 * - **Reads over `_meta`.** `sessionOwner` and `isOwnedElsewhere` interpret an
 *   extension field the wire carries as free-form JSON.
 */

export type {
  AgentCapabilities,
  AssistantContentBlock,
  AudioContent,
  AuthMethod,
  ConfigOption,
  ConfigOptionType,
  ConfigOptionValue,
  ContentBlock,
  DiffContent,
  ImageContent,
  ImplementationInfo,
  InitializeResult,
  JsonRpcError,
  JsonValue,
  McpCapabilities,
  PermissionOption,
  PermissionOptionKind,
  PermissionOutcome,
  PlanEntry,
  PlanEntryPriority,
  PlanEntryStatus,
  PromptCapabilities,
  RegularContent,
  RequestPermissionParams,
  RequestPermissionResult,
  ResourceBody,
  ResourceContent,
  ResourceLinkContent,
  SessionCapabilities,
  SessionInfo,
  SessionListResult,
  SessionLoadResult,
  SessionNewResult,
  SessionPromptResult,
  SessionSetConfigOptionResult,
  SessionSteeringResult,
  SlashCommand,
  SlashCommandCategory,
  SlashCommandInput,
  SteeringOutcome,
  StopReason,
  TerminalContent,
  TextContent,
  ToolCallContent,
  ToolCallLocation,
  ToolCallReference,
  ToolCallStatus,
  ToolKind,
  TranscriptRow,
  UserContentBlock,
} from "./types.generated";

// The `/api/*` reads that now have a Rust type behind them. `CommandsResponse`
// below is the one that stays hand-written: its array carries two shapes and
// the page narrows to the one it renders.
export type {
  ActionResult,
  AgentEntry,
  AgentOption,
  AgentsResponse,
  FilesResponse,
  HistorySnapshot,
  KernelLoopOption,
  McpServerEntry,
  McpStatus,
  ModelOption,
  ModelsResponse,
  OutOfRangeRuntime,
  PluginEntry,
  PluginPlaneStatus,
  PluginRuntimeStatus,
  PluginStatus,
  ResolvedRuntime,
  RewindCheckpoint,
  RewindResponse,
  ServerInfo,
  SkillEntry,
  SkillsResponse,
  TaskEntry,
  TasksResponse,
  UsageResponse,
  WebUiSource,
} from "./types.generated";

import type {
  ContentBlock,
  JsonValue,
  RequestPermissionResult,
  SessionInfo,
  SessionUpdate as WireSessionUpdate,
  SlashCommand,
  TranscriptRow,
} from "./types.generated";

// --- Permission answers, with the one field rebon adds ---------------------------------

/**
 * The body of a `session/request_permission` response.
 *
 * `extraText` is rebon's, not ACP's: it carries the note the user types beside
 * a permission choice (a workflow revision, say). `serve` reads it straight off
 * the raw JSON in `crates/rebon-cli/src/serve/hosted.rs`, so no Rust type holds
 * it and generation cannot know about it — hence this wrapper rather than a
 * field in `types.generated`.
 */
export interface RequestPermissionWireResult {
  outcome: RequestPermissionResult & { extraText?: string };
  updatedInput?: JsonValue;
}

// --- session/update, as this page accepts it ------------------------------------------

/**
 * Every `session/update` the wire defines, plus what this client chooses to
 * tolerate on top of it.
 *
 * The three extra branches are not protocol — they are the page's answer to
 * talking to a server it did not ship with:
 *
 * - `user_message_chunk` is sent by third-party ACP agents `rebon serve` can
 *   proxy, which is why it has no Rust counterpart.
 * - `compacting_started` / `compacting_done` carried camelCase field names
 *   before the snake_case ones the Rust types emit today; a running server
 *   from either side of that change stays readable.
 * - The open branch keeps an update this build has never heard of from being
 *   a type error. Narrow on `sessionUpdate` before reading anything else.
 */
export type SessionUpdate =
  | WireSessionUpdate
  | { sessionUpdate: "user_message_chunk"; content: ContentBlock }
  | { sessionUpdate: "compacting_started"; messagesBefore?: number }
  | { sessionUpdate: "compacting_done"; messagesAfter?: number; usedModel?: boolean }
  | { sessionUpdate: string; [key: string]: unknown };

export interface SessionUpdateParams {
  sessionId: string;
  update: SessionUpdate;
}

// --- Session ownership, read out of `_meta` -------------------------------------------

/** What `_meta.rebon.owner` says about who is writing a listed session. */
export interface SessionOwner {
  /** Some Rebon process holds this session's active lock. */
  active: boolean;
  /** ...and it is this server, so opening it here just works. */
  heldHere: boolean;
}

export function sessionOwner(session: SessionInfo): SessionOwner {
  const owner = (session._meta as { rebon?: { owner?: Partial<SessionOwner> } } | undefined)?.rebon?.owner;
  return { active: Boolean(owner?.active), heldHere: Boolean(owner?.heldHere) };
}

/**
 * A session another process is writing. Opening it is refused, so the list
 * says so up front instead of letting the click fail.
 */
export function isOwnedElsewhere(session: SessionInfo): boolean {
  const owner = sessionOwner(session);
  return owner.active && !owner.heldHere;
}

/** `AskUserQuestion` tool input, as its `toolInput` carries it. */
export interface AskUserQuestionInput {
  questions: Array<{
    question: string;
    header?: string;
    options: Array<{ label: string; description?: string; preview?: string }>;
    multiSelect?: boolean;
  }>;
  metadata?: Record<string, unknown>;
}

// --- History (Anthropic-shaped, from /api/history) ------------------------------------------

/** @deprecated The shape of the `messages` field below. Goes with it. */
export type HistoryBlock =
  | { type: "text"; text: string }
  | { type: "thinking"; thinking: string }
  | { type: "image"; source?: { type: string; media_type?: string; data?: string } }
  | { type: "tool_use"; id: string; name: string; input: unknown }
  | {
      type: "tool_result";
      tool_use_id: string;
      content: string | Array<{ type: string; text?: string }>;
      is_error?: boolean;
    }
  | { type: string; [key: string]: unknown };

/** @deprecated One entry of the `messages` field below. Goes with it. */
export interface HistoryMessage {
  role: "user" | "assistant";
  content: HistoryBlock[] | string;
}

export interface HistoryResponse {
  sessionId: string;
  cwd: string;
  title?: string | null;
  /**
   * The display rows the terminal draws, from the one producer
   * (`rebon_render::transcript_replay::replayed_rows`). Reminders are taken
   * back out of the user's own words instead of deleting the block, tools
   * that render in their own surface are gone, and each tool result is
   * already folded onto its `tool_use`.
   *
   * This is what the page reads. Optional only so a server from before
   * these rows existed still opens a session, with an empty transcript
   * rather than a type error.
   */
  rows?: TranscriptRow[];
  /**
   * @deprecated The model's view, folded a second and different way. Served
   * one more release for clients built against it; nothing in this page
   * reads it. Deleted next release together with `is_injected_context` in
   * `crates/rebon-cli/src/serve/api.rs`.
   */
  messages: HistoryMessage[];
}

// --- /api/* --------------------------------------------------------------------------------

export interface CommandsResponse {
  commands: SlashCommand[];
}

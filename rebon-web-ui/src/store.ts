/* The page's state: one zustand store, fed by the ACP client and the
 * `/api/*` reads. Transcript rendering is a pure projection of `items`;
 * every `session/update` becomes an edit to that list. */

import { create } from "zustand";

import { AcpClient, describeError, type ConnectionState } from "./acp/client";
import type {
  ConfigOption,
  AssistantContentBlock,
  ContentBlock,
  InitializeResult,
  PlanEntry,
  RequestPermissionParams,
  RequestPermissionWireResult,
  ServerInfo,
  SessionInfo,
  SessionListResult,
  SessionNewResult,
  SessionPromptResult,
  SessionSetConfigOptionResult,
  SessionSteeringResult,
  SessionUpdate,
  SessionUpdateParams,
  SlashCommand,
  ToolCallContent,
  ToolCallLocation,
  ToolCallStatus,
  ToolKind,
  TranscriptRow,
  UserContentBlock,
} from "./acp/types";
import { api, getToken, loadToken, setToken, wsUrl } from "./api";
import { tt } from "./i18n";

// --- transcript items ----------------------------------------------------------

export interface UserItem {
  kind: "user";
  id: string;
  text: string;
  images: Array<{ mimeType: string; data: string }>;
  attachments: Array<{ name: string; size?: number }>;
  queued?: boolean;
}

export interface AssistantItem {
  kind: "assistant";
  id: string;
  text: string;
  streaming: boolean;
  /** Preformatted text (a server-side report such as `/status`), not Markdown. */
  plain?: boolean;
}

export interface ThinkingItem {
  kind: "thinking";
  id: string;
  text: string;
  done: boolean;
}

export interface ToolItem {
  kind: "tool";
  id: string;
  title: string;
  toolKind: ToolKind | string;
  status: ToolCallStatus;
  content: ToolCallContent[];
  locations: ToolCallLocation[];
  rawInput?: unknown;
  rawOutput?: unknown;
  autoAllowed?: string;
  /** Plain text output, for history rows that carry a tool_result. */
  resultText?: string;
  resultIsError?: boolean;
}

export interface SystemItem {
  kind: "system";
  id: string;
  text: string;
  level: "info" | "warn" | "error";
  markdown?: boolean;
}

export type TranscriptItem = UserItem | AssistantItem | ThinkingItem | ToolItem | SystemItem;

export interface PendingPermission {
  id: number | string;
  params: RequestPermissionParams;
  receivedAt: number;
}

export interface Toast {
  id: number;
  text: string;
  level: "info" | "error";
}

/** A tab of the right workbench. */
export type WorkbenchTab =
  | "plan"
  | "tasks"
  | "skills"
  | "agents"
  | "mcp"
  | "plugins"
  | "status"
  | "rewind"
  | "models"
  | "help"
  | "shortcuts";

/** What `openPanel` accepts: a workbench tab, or the settings modal. */
export type Panel = WorkbenchTab | "settings";

export type Theme = "system" | "light" | "dark";
export type Accent = "azure" | "teal" | "plum";
export type Language = "en" | "zh";

export interface Attachment {
  id: string;
  name: string;
  mimeType: string;
  size: number;
  /** Base64 payload for images; text for files. */
  data: string;
  kind: "image" | "text";
  previewUrl?: string;
}

// --- helpers ------------------------------------------------------------------------

let counter = 0;
const uid = (prefix: string) => `${prefix}-${Date.now().toString(36)}-${(counter++).toString(36)}`;

function remembered(key: string, fallback: string): string {
  try {
    return localStorage.getItem(`rebon.${key}`) ?? fallback;
  } catch {
    return fallback;
  }
}

function remember(key: string, value: string | null): void {
  try {
    if (value === null) localStorage.removeItem(`rebon.${key}`);
    else localStorage.setItem(`rebon.${key}`, value);
  } catch {
    /* ignore */
  }
}

function textOf(block: ContentBlock): string {
  if (block.type === "text") return String((block as { text: string }).text ?? "");
  return "";
}

function blocksToText(blocks: ContentBlock[]): string {
  return blocks.map(textOf).filter(Boolean).join("\n");
}

// --- store -----------------------------------------------------------------------------

export interface State {
  // connection
  hasToken: boolean;
  connection: ConnectionState;
  connectionDetail: string | null;
  initialize: InitializeResult | null;
  info: ServerInfo | null;

  // sessions
  cwd: string;
  sessions: SessionInfo[];
  sessionId: string | null;
  sessionTitle: string | null;
  sessionLoading: boolean;
  configOptions: ConfigOption[];
  serverCommands: SlashCommand[];
  catalog: SlashCommand[];
  runningTurns: Record<string, boolean>;
  ownTurn: boolean;

  // transcript
  items: TranscriptItem[];
  plan: PlanEntry[];
  usage: { input: number; output: number };
  compacting: boolean;
  historyLoaded: boolean;
  /** The next assistant text is a preformatted server report. */
  plainReply: boolean;

  // ui
  status: string;
  statusError: boolean;
  toasts: Toast[];
  /** The workbench tab shown when the workbench is open. */
  panel: WorkbenchTab;
  panelArg: string | null;
  workbenchOpen: boolean;
  settingsOpen: boolean;
  theme: Theme;
  accent: Accent;
  language: Language;
  /** Mobile: the sidebar drawn over the page. */
  sidebarOpen: boolean;
  /** Desktop: the sidebar folded away. */
  sidebarCollapsed: boolean;
  permissions: PendingPermission[];
  draft: string;
  attachments: Attachment[];

  // actions
  boot: () => void;
  reconnect: () => void;
  refreshSessions: () => Promise<void>;
  setCwd: (cwd: string) => void;
  newSession: (cwd?: string) => Promise<string | null>;
  openSession: (sessionId: string, options?: { keepTranscript?: boolean }) => Promise<void>;
  closeSession: () => void;
  sendPrompt: (text: string, attachments?: Attachment[], options?: { meta?: Record<string, unknown>; plain?: boolean }) => Promise<void>;
  steer: (text: string) => Promise<void>;
  cancelTurn: () => void;
  setConfigOption: (configId: string, value: string) => Promise<void>;
  answerPermission: (id: number | string, result: RequestPermissionWireResult) => void;
  dismissPermission: (id: number | string) => void;
  loadCatalog: () => Promise<void>;
  addSystem: (text: string, level?: SystemItem["level"], markdown?: boolean) => void;
  clearTranscript: () => void;
  setStatus: (text: string, isError?: boolean) => void;
  toast: (text: string, level?: Toast["level"]) => void;
  dismissToast: (id: number) => void;
  openPanel: (panel: Panel | null, arg?: string | null) => void;
  toggleWorkbench: (open?: boolean) => void;
  setSettingsOpen: (open: boolean) => void;
  setTheme: (theme: Theme) => void;
  setAccent: (accent: Accent) => void;
  setLanguage: (language: Language) => void;
  toggleSidebar: (open?: boolean) => void;
  toggleSidebarCollapsed: () => void;
  setDraft: (draft: string) => void;
  setAttachments: (attachments: Attachment[]) => void;
}

let client: AcpClient | null = null;

export function acp(): AcpClient {
  if (!client) throw new Error("client not started");
  return client;
}

export const useStore = create<State>((set, get) => {
  const update = (fn: (items: TranscriptItem[]) => TranscriptItem[]) => set((state) => ({ items: fn(state.items) }));

  const lastOf = <K extends TranscriptItem["kind"]>(items: TranscriptItem[], kind: K): Extract<TranscriptItem, { kind: K }> | null => {
    const last = items[items.length - 1];
    return last && last.kind === kind ? (last as Extract<TranscriptItem, { kind: K }>) : null;
  };

  const finishStreaming = (items: TranscriptItem[]): TranscriptItem[] =>
    items.map((item) => {
      if (item.kind === "assistant" && item.streaming) return { ...item, streaming: false };
      if (item.kind === "thinking" && !item.done) return { ...item, done: true };
      return item;
    });

  const appendAssistant = (text: string) =>
    update((items) => {
      const last = lastOf(items, "assistant");
      if (last && last.streaming) {
        return [...items.slice(0, -1), { ...last, text: last.text + text }];
      }
      const closed = finishStreaming(items);
      return [...closed, { kind: "assistant", id: uid("a"), text, streaming: true, plain: get().plainReply || undefined }];
    });

  const appendThinking = (text: string) =>
    update((items) => {
      const last = lastOf(items, "thinking");
      if (last && !last.done) {
        return [...items.slice(0, -1), { ...last, text: last.text + text }];
      }
      const closed = finishStreaming(items);
      return [...closed, { kind: "thinking", id: uid("t"), text, done: false }];
    });

  const endThinking = () =>
    update((items) => items.map((item) => (item.kind === "thinking" && !item.done ? { ...item, done: true } : item)));

  const upsertTool = (toolCallId: string, patch: Partial<ToolItem>) =>
    update((items) => {
      const index = items.findIndex((item) => item.kind === "tool" && item.id === toolCallId);
      if (index >= 0) {
        const existing = items[index] as ToolItem;
        const merged: ToolItem = {
          ...existing,
          ...patch,
          content: patch.content && patch.content.length ? patch.content : existing.content,
          locations: patch.locations && patch.locations.length ? patch.locations : existing.locations,
          rawInput: patch.rawInput ?? existing.rawInput,
          rawOutput: patch.rawOutput ?? existing.rawOutput,
        };
        const next = items.slice();
        next[index] = merged;
        return next;
      }
      const closed = finishStreaming(items);
      return [
        ...closed,
        {
          kind: "tool",
          id: toolCallId,
          title: patch.title ?? toolCallId,
          toolKind: patch.toolKind ?? "other",
          status: patch.status ?? "pending",
          content: patch.content ?? [],
          locations: patch.locations ?? [],
          rawInput: patch.rawInput,
          rawOutput: patch.rawOutput,
          autoAllowed: patch.autoAllowed,
          resultText: patch.resultText,
          resultIsError: patch.resultIsError,
        },
      ];
    });

  const onUpdate = (params: SessionUpdateParams) => {
    const { sessionId, update: upd } = params;
    const state = get();
    if (!upd) return;
    if (sessionId !== state.sessionId) {
      if (upd.sessionUpdate === "session_info_update") void state.refreshSessions();
      return;
    }
    applyUpdate(upd);
  };

  const applyUpdate = (upd: SessionUpdate) => {
    switch (upd.sessionUpdate) {
      case "agent_message_chunk": {
        const content = (upd as { content: ContentBlock }).content;
        if (content?.type === "text") appendAssistant(content.text);
        else if (content?.type === "image") {
          update((items) => [
            ...finishStreaming(items),
            { kind: "system", id: uid("s"), text: `![image](data:${content.mimeType};base64,${content.data})`, level: "info", markdown: true },
          ]);
        }
        break;
      }
      case "user_message_chunk":
        break;
      case "queued_user_message": {
        const blocks = (upd as { content: ContentBlock[] }).content ?? [];
        update((items) => [
          ...finishStreaming(items),
          {
            kind: "user",
            id: uid("u"),
            text: blocksToText(blocks),
            images: blocks.filter((b): b is Extract<ContentBlock, { type: "image" }> => b.type === "image").map((b) => ({ mimeType: b.mimeType, data: b.data })),
            attachments: [],
            queued: true,
          },
        ]);
        break;
      }
      case "thinking_delta":
        appendThinking(String((upd as { text: string }).text ?? ""));
        break;
      case "thinking_end":
        endThinking();
        break;
      case "tool_call": {
        const u = upd as Extract<SessionUpdate, { sessionUpdate: "tool_call" }>;
        upsertTool(u.toolCallId, {
          title: u.title,
          toolKind: u.kind,
          status: u.status,
          content: u.content,
          locations: u.locations,
          rawInput: u.rawInput,
          rawOutput: u.rawOutput,
        });
        break;
      }
      case "tool_call_update": {
        const u = upd as Extract<SessionUpdate, { sessionUpdate: "tool_call_update" }>;
        upsertTool(u.toolCallId, {
          title: u.title,
          status: u.status,
          content: u.content,
          locations: u.locations,
          rawOutput: u.rawOutput,
        });
        break;
      }
      case "tool_call_auto_mode_allowed": {
        const u = upd as { toolCallId: string; source?: string };
        upsertTool(u.toolCallId, { autoAllowed: u.source ?? "unspecified" });
        break;
      }
      case "plan":
        set({ plan: (upd as { entries: PlanEntry[] }).entries ?? [] });
        break;
      case "compacting_started": {
        const before = (upd as { messages_before?: number; messagesBefore?: number });
        set({ compacting: true });
        get().setStatus(tt().compacting(String(before.messages_before ?? before.messagesBefore ?? "?")));
        break;
      }
      case "compacting_done": {
        const after = upd as { messages_after?: number; messagesAfter?: number };
        set({ compacting: false });
        get().setStatus("");
        get().addSystem(tt().compacted(String(after.messages_after ?? after.messagesAfter ?? "?")));
        break;
      }
      case "context_reset": {
        const plan = (upd as { plan?: string }).plan;
        set({ items: [], plan: [] });
        get().addSystem(tt().contextReset);
        if (plan) get().addSystem(plan, "info", true);
        break;
      }
      case "session_info_update": {
        const u = upd as { title?: string };
        if (u.title) set({ sessionTitle: u.title });
        void get().refreshSessions();
        break;
      }
      case "config_option_update":
        set({ configOptions: (upd as { configOptions: ConfigOption[] }).configOptions ?? [] });
        break;
      case "slash_commands":
        set({ serverCommands: (upd as { commands: SlashCommand[] }).commands ?? [] });
        break;
      case "token_usage": {
        const u = upd as { inputTokens?: number; outputTokens?: number };
        set((state) => ({
          usage: {
            input: u.inputTokens ?? state.usage.input,
            output: u.outputTokens ?? state.usage.output,
          },
        }));
        break;
      }
      default:
        break;
    }
  };

  const onNotification = (method: string, params: unknown) => {
    if (method === "session/update") {
      onUpdate(params as SessionUpdateParams);
      return;
    }
    if (method === "_serve/turn") {
      const p = params as { sessionId: string; state: "running" | "idle"; stopReason?: string; error?: string };
      set((state) => {
        const runningTurns = { ...state.runningTurns };
        if (p.state === "running") runningTurns[p.sessionId] = true;
        else delete runningTurns[p.sessionId];
        return { runningTurns };
      });
      if (p.state === "idle" && p.sessionId === get().sessionId && !get().ownTurn) {
        update(finishStreaming);
        if (p.error) get().addSystem(tt().turnFailed(p.error), "error");
        else if (p.stopReason && p.stopReason !== "end_turn") get().addSystem(tt().turnEnded(p.stopReason), "warn");
        get().setStatus("");
      }
      return;
    }
    // The session's host answered a permission somewhere else — in another
    // tab, in a terminal, or by moving on. The card here is stale, and the
    // request it belongs to will never be answered from this page.
    if (method === "_serve/permission_resolved") {
      const p = params as { sessionId: string; requestId: string };
      set((state) => ({ permissions: state.permissions.filter((entry) => String(entry.id) !== String(p.requestId)) }));
      return;
    }
    // The server fell behind its session's event stream. The transcript on
    // disk is the authority for what was missed, so re-read it.
    if (method === "_serve/reload") {
      const p = params as { sessionId: string };
      if (p.sessionId === get().sessionId) void get().openSession(p.sessionId);
      return;
    }
  };

  const onServerRequest = (method: string, id: number | string, params: unknown) => {
    if (method === "session/request_permission") {
      set((state) => {
        if (state.permissions.some((p) => String(p.id) === String(id))) return {};
        return {
          permissions: [...state.permissions, { id, params: params as RequestPermissionParams, receivedAt: Date.now() }],
        };
      });
      return;
    }
    acp().respondError(id, -32601, `Method not found: ${method}`);
  };

  const onOpen = async () => {
    const c = acp();
    const initialize = await c.request<InitializeResult>("initialize", {
      protocolVersion: 1,
      clientCapabilities: { fs: { readTextFile: false, writeTextFile: false } },
      clientInfo: { name: "rebon-web-ui", version: __APP_VERSION__ },
    });
    set({ initialize });
    const info = await api.info();
    set((state) => ({
      info,
      cwd: state.cwd || info.cwd,
      runningTurns: Object.fromEntries((info.activeTurns ?? []).map((id) => [id, true])),
    }));
    await get().refreshSessions();
    void get().loadCatalog();
    const { sessionId, ownTurn } = get();
    if (sessionId) await get().openSession(sessionId, { keepTranscript: ownTurn });
    get().setStatus("");
  };

  return {
    hasToken: false,
    connection: "closed",
    connectionDetail: null,
    initialize: null,
    info: null,

    cwd: remembered("cwd", ""),
    sessions: [],
    sessionId: remembered("session", "") || null,
    sessionTitle: null,
    sessionLoading: false,
    configOptions: [],
    serverCommands: [],
    catalog: [],
    runningTurns: {},
    ownTurn: false,

    items: [],
    plan: [],
    usage: { input: 0, output: 0 },
    compacting: false,
    historyLoaded: false,
    plainReply: false,

    status: "",
    statusError: false,
    toasts: [],
    panel: (remembered("panel", "plan") as WorkbenchTab) || "plan",
    panelArg: null,
    workbenchOpen: remembered("workbench", "0") === "1",
    settingsOpen: false,
    theme: (remembered("theme", "system") as Theme) || "system",
    accent: (remembered("accent", "azure") as Accent) || "azure",
    language: ((remembered("language", "") as Language) || ((navigator.language || "").toLowerCase().startsWith("zh") ? "zh" : "en")) as Language,
    sidebarOpen: false,
    sidebarCollapsed: remembered("sidebarCollapsed", "0") === "1",
    permissions: [],
    draft: "",
    attachments: [],

    boot: () => {
      const token = loadToken();
      setToken(token);
      set({ hasToken: Boolean(token) });
      if (!token) {
        set({ connection: "closed", connectionDetail: "No token. Open the URL printed by `rebon serve`." });
        return;
      }
      client = new AcpClient(wsUrl, {
        onState: (connection, detail) => {
          set({ connection, connectionDetail: detail ?? null });
          if (connection === "closed") {
            const delay = client ? Math.round(client.nextReconnectDelay / 1000) : 1;
            get().setStatus(detail === "unauthorized" ? tt().tokenRefused : tt().reconnectIn(delay), true);
          }
        },
        onNotification,
        onServerRequest,
        onOpen,
      });
      client.connect();
    },

    reconnect: () => client?.reconnectNow(),

    refreshSessions: async () => {
      if (!client?.connected) return;
      const cwd = get().cwd || get().info?.cwd || "";
      try {
        const result = await acp().request<SessionListResult>("session/list", { cwd });
        const sessions = (result.sessions ?? []).slice().sort((a, b) => String(b.updatedAt ?? "").localeCompare(String(a.updatedAt ?? "")));
        set({ sessions });
        const current = get().sessionId;
        if (current) {
          const match = sessions.find((s) => s.sessionId === current);
          if (match?.title && match.title !== get().sessionTitle) set({ sessionTitle: match.title });
        }
      } catch (err) {
        get().toast(`Could not list sessions: ${describeError(err)}`, "error");
      }
    },

    setCwd: (cwd) => {
      set({ cwd });
      remember("cwd", cwd);
      void get().refreshSessions();
    },

    newSession: async (cwdOverride) => {
      const cwd = (cwdOverride ?? get().cwd ?? "").trim() || get().info?.cwd || "";
      set({ cwd });
      remember("cwd", cwd);
      try {
        const result = await acp().request<SessionNewResult>("session/new", { cwd, mcpServers: [] });
        set({
          sessionId: result.sessionId,
          sessionTitle: null,
          configOptions: result.configOptions ?? [],
          serverCommands: result.slashCommands ?? [],
          items: [],
          plan: [],
          usage: { input: 0, output: 0 },
          historyLoaded: true,
          ownTurn: false,
        });
        remember("session", result.sessionId);
        get().setStatus("");
        await get().refreshSessions();
        return result.sessionId;
      } catch (err) {
        get().toast(`Could not start a session: ${describeError(err)}`, "error");
        return null;
      }
    },

    openSession: async (sessionId, options = {}) => {
      const session = get().sessions.find((s) => s.sessionId === sessionId);
      const cwd = session?.cwd || get().cwd || get().info?.cwd || "";
      set({ sessionLoading: true });
      try {
        const result = await acp().request<SessionNewResult>("session/load", { sessionId, cwd, mcpServers: [] });
        set({
          sessionId: result.sessionId,
          sessionTitle: session?.title ?? get().sessionTitle,
          configOptions: result.configOptions ?? [],
          serverCommands: result.slashCommands ?? [],
          cwd,
        });
        remember("session", result.sessionId);
        remember("cwd", cwd);
        if (!options.keepTranscript) {
          set({ items: [], plan: [], usage: { input: 0, output: 0 }, historyLoaded: false });
          const history = await api.history(sessionId, cwd);
          if (get().sessionId !== sessionId) return;
          if (history.title) set({ sessionTitle: history.title });
          set({ items: importHistory(history.rows ?? []), historyLoaded: true });
          if (get().runningTurns[sessionId]) get().setStatus(tt().working);
          else get().setStatus("");
        }
      } catch (err) {
        get().toast(`Could not open ${sessionId}: ${describeError(err)}`, "error");
        if (get().sessionId === sessionId) {
          set({ sessionId: null, sessionTitle: null, items: [], plan: [] });
          remember("session", null);
        }
      } finally {
        set({ sessionLoading: false });
      }
    },

    closeSession: () => {
      set({ sessionId: null, sessionTitle: null, items: [], plan: [], configOptions: [], usage: { input: 0, output: 0 } });
      remember("session", null);
    },

    sendPrompt: async (text, attachments = [], options = {}) => {
      const state = get();
      let sessionId = state.sessionId;
      if (!sessionId) {
        sessionId = await get().newSession();
        if (!sessionId) return;
      }
      const prompt: ContentBlock[] = [];
      const images: UserItem["images"] = [];
      const files: UserItem["attachments"] = [];
      for (const attachment of attachments) {
        if (attachment.kind === "image") {
          prompt.push({ type: "image", mimeType: attachment.mimeType, data: attachment.data });
          images.push({ mimeType: attachment.mimeType, data: attachment.data });
        } else {
          prompt.push({
            type: "resource",
            resource: { uri: `file:///${attachment.name.replace(/^\/+/, "")}`, mimeType: attachment.mimeType || "text/plain", text: attachment.data },
          });
          files.push({ name: attachment.name, size: attachment.size });
        }
      }
      if (text.trim() || prompt.length === 0) prompt.push({ type: "text", text });
      update((items) => [...finishStreaming(items), { kind: "user", id: uid("u"), text, images, attachments: files }]);
      set({ ownTurn: true, runningTurns: { ...get().runningTurns, [sessionId]: true }, plainReply: Boolean(options.plain) });
      get().setStatus(tt().working);
      try {
        const params: Record<string, unknown> = { sessionId, prompt };
        if (options.meta) params._meta = options.meta;
        const result = await acp().request<SessionPromptResult>("session/prompt", params);
        update(finishStreaming);
        if (result.stopReason && result.stopReason !== "end_turn") {
          get().addSystem(tt().turnEnded(result.stopReason), result.stopReason === "cancelled" ? "info" : "warn");
        }
        void get().refreshSessions();
      } catch (err) {
        update(finishStreaming);
        get().addSystem(tt().turnFailed(describeError(err)), "error");
      } finally {
        set((s) => {
          const runningTurns = { ...s.runningTurns };
          delete runningTurns[sessionId as string];
          return { ownTurn: false, runningTurns, compacting: false, plainReply: false };
        });
        get().setStatus("");
      }
    },

    steer: async (text) => {
      const { sessionId } = get();
      if (!sessionId) return;
      const supported = Boolean((get().initialize?._meta as { steering?: { supported?: boolean } } | undefined)?.steering?.supported);
      if (!supported) {
        // The server queues a prompt that arrives mid-turn.
        void get().sendPrompt(text);
        return;
      }
      update((items) => [...items, { kind: "user", id: uid("u"), text, images: [], attachments: [], queued: true }]);
      try {
        const result = await acp().request<SessionSteeringResult>("_session/steering", {
          sessionId,
          prompt: [{ type: "text", text }],
        });
        if (result.outcome === "startedNewTurn") get().addSystem(tt().steeredNewTurn);
      } catch (err) {
        get().addSystem(`Could not steer: ${describeError(err)}`, "error");
      }
    },

    cancelTurn: () => {
      const { sessionId } = get();
      if (!sessionId) return;
      try {
        acp().notify("session/cancel", { sessionId });
        get().setStatus(tt().cancelling);
      } catch (err) {
        get().toast(describeError(err), "error");
      }
    },

    setConfigOption: async (configId, value) => {
      const { sessionId } = get();
      if (!sessionId) {
        get().toast("Start or open a session first.");
        return;
      }
      try {
        const result = await acp().request<SessionSetConfigOptionResult>("session/set_config_option", { sessionId, configId, value });
        set({ configOptions: result.configOptions ?? get().configOptions });
        const option = get().configOptions.find((o) => o.id === configId);
        const label = option?.options.find((o) => o.value === value)?.name ?? value;
        get().addSystem(tt().changedTo(option?.name ?? configId, label));
      } catch (err) {
        get().toast(`${configId}: ${describeError(err)}`, "error");
        throw err;
      }
    },

    answerPermission: (id, result) => {
      set((state) => ({ permissions: state.permissions.filter((p) => String(p.id) !== String(id)) }));
      try {
        if (!acp().respond(id, result)) get().toast(tt().alreadyAnswered);
      } catch (err) {
        get().toast(describeError(err), "error");
      }
    },

    dismissPermission: (id) => {
      get().answerPermission(id, { outcome: { outcome: "cancelled" } });
    },

    loadCatalog: async () => {
      try {
        const result = await api.commands();
        set({ catalog: result.commands ?? [] });
      } catch (err) {
        console.warn("commands catalog unavailable", err);
      }
    },

    addSystem: (text, level = "info", markdown = false) =>
      update((items) => [...items, { kind: "system", id: uid("s"), text, level, markdown }]),

    clearTranscript: () => set({ items: [], plan: [] }),

    setStatus: (status, statusError = false) => set({ status, statusError }),

    toast: (text, level = "info") => {
      const id = Date.now() + Math.random();
      set((state) => ({ toasts: [...state.toasts, { id, text, level }] }));
      window.setTimeout(() => get().dismissToast(id), level === "error" ? 7000 : 4000);
    },

    dismissToast: (id) => set((state) => ({ toasts: state.toasts.filter((t) => t.id !== id) })),

    openPanel: (panel, arg = null) => {
      if (panel === null) {
        set({ workbenchOpen: false, settingsOpen: false });
        remember("workbench", "0");
        return;
      }
      if (panel === "settings") {
        set({ settingsOpen: true, sidebarOpen: false });
        return;
      }
      set({ panel, panelArg: arg, workbenchOpen: true, sidebarOpen: false });
      remember("panel", panel);
      remember("workbench", "1");
    },

    toggleWorkbench: (open) => {
      const next = open ?? !get().workbenchOpen;
      set({ workbenchOpen: next });
      remember("workbench", next ? "1" : "0");
    },

    setSettingsOpen: (open) => set({ settingsOpen: open }),

    setLanguage: (language) => {
      set({ language });
      remember("language", language);
      document.documentElement.lang = language === "zh" ? "zh-CN" : "en";
    },

    toggleSidebarCollapsed: () => {
      const next = !get().sidebarCollapsed;
      set({ sidebarCollapsed: next });
      remember("sidebarCollapsed", next ? "1" : "0");
    },

    setTheme: (theme) => {
      set({ theme });
      remember("theme", theme);
      applyTheme(theme, get().accent);
    },

    setAccent: (accent) => {
      set({ accent });
      remember("accent", accent);
      applyTheme(get().theme, accent);
    },

    toggleSidebar: (open) => set((state) => ({ sidebarOpen: open ?? !state.sidebarOpen })),

    setDraft: (draft) => set({ draft }),

    setAttachments: (attachments) => set({ attachments }),
  };
});

export function applyTheme(theme: Theme, accent: Accent): void {
  const root = document.documentElement;
  if (theme === "system") root.removeAttribute("data-theme");
  else root.setAttribute("data-theme", theme);
  if (accent === "azure") root.removeAttribute("data-accent");
  else root.setAttribute("data-accent", accent);
}

// --- history import -------------------------------------------------------------------

/**
 * Turn the display rows the server sends into transcript items.
 *
 * The rows come from the one producer the terminal draws
 * (`rebon_render::transcript_replay::replayed_rows`), and they arrive
 * already folded: rows that only carried a tool result are gone, each
 * result is on the `tool_use` block it belongs to as `status` /
 * `tool_call_content` / `raw_output`, injected reminders are out of the
 * user's own words, and tools that render in their own surface never
 * appear. So this walk pairs nothing and hides nothing — it maps one row
 * to the items that draw it, and anything it does not recognise is a row
 * the terminal does not draw either.
 */
export function importHistory(rows: TranscriptRow[]): TranscriptItem[] {
  const items: TranscriptItem[] = [];
  for (const row of rows) {
    if (row.type === "user") {
      const blocks = row.message?.content ?? [];
      const text = blocks
        .filter((b): b is Extract<UserContentBlock, { type: "text" }> => b.type === "text")
        .map((b) => b.text)
        .join("\n");
      const images = blocks
        .filter((b) => b.type === "image")
        .map((b) => {
          const source = (b as { source?: { media_type?: string; data?: string } }).source;
          return source?.data ? { mimeType: source.media_type ?? "image/png", data: source.data } : null;
        })
        .filter((v): v is { mimeType: string; data: string } => v !== null);
      if (text.trim() || images.length) items.push({ kind: "user", id: row.uuid || uid("u"), text, images, attachments: [] });
    } else if (row.type === "assistant") {
      for (const block of row.message?.content ?? []) {
        if (block.type === "text" && block.text) {
          items.push({ kind: "assistant", id: uid("a"), text: block.text, streaming: false });
        } else if (block.type === "thinking" && block.thinking) {
          items.push({ kind: "thinking", id: uid("t"), text: block.thinking, done: true });
        } else if (block.type === "tool_use") {
          items.push(toolItemFromRow(block));
        }
      }
    }
  }
  return items;
}

/** One `tool_use` block off the wire, with its result already on it. */
function toolItemFromRow(block: Extract<AssistantContentBlock, { type: "tool_use" }>): ToolItem {
  const item: ToolItem = {
    kind: "tool",
    id: block.id,
    title: block.name,
    toolKind: kindForTool(block.name),
    status: block.status ?? "completed",
    content: block.tool_call_content ?? [],
    locations: [],
    rawInput: block.input,
  };
  // A string output is the terminal's own text, so show it as text; a
  // structured one goes through the JSON view.
  if (typeof block.raw_output === "string") {
    item.resultText = block.raw_output;
    item.resultIsError = item.status === "failed";
  } else if (block.raw_output !== undefined && block.raw_output !== null) {
    item.rawOutput = block.raw_output;
  }
  return item;
}

export function kindForTool(name: string): ToolKind {
  const lower = String(name).toLowerCase();
  if (lower.includes("read") || lower === "glob" || lower === "grep" || lower === "ls") return "read";
  if (lower.includes("edit") || lower.includes("write") || lower.includes("notebook")) return "edit";
  if (lower.includes("bash") || lower.includes("shell") || lower.includes("powershell") || lower.includes("exec")) return "execute";
  if (lower.includes("fetch") || lower.includes("search")) return "fetch";
  if (lower.includes("delete") || lower.includes("remove")) return "delete";
  if (lower.includes("move") || lower.includes("rename")) return "move";
  if (lower.includes("think") || lower.includes("plan")) return "think";
  return "other";
}

export const selectTurnActive = (state: State): boolean =>
  state.ownTurn || Boolean(state.sessionId && state.runningTurns[state.sessionId]);

export { describeError, getToken };

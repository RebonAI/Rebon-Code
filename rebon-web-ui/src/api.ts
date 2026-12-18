/* The `/api/*` reads and the few POST actions beside the ACP socket. Every
 * call carries the per-run token as a bearer header. */

import type {
  AgentsResponse,
  CommandsResponse,
  FilesResponse,
  HistoryResponse,
  McpStatus,
  ModelsResponse,
  PluginStatus,
  RewindResponse,
  ActionResult,
  ServerInfo,
  SkillsResponse,
  TasksResponse,
  UsageResponse,
} from "./acp/types";

const TOKEN_KEY = "rebon.token";

/** The token from the URL (kept out of the address bar) or session storage. */
export function loadToken(): string | null {
  const params = new URLSearchParams(location.search);
  let token = params.get("token");
  try {
    if (token) sessionStorage.setItem(TOKEN_KEY, token);
    else token = sessionStorage.getItem(TOKEN_KEY);
  } catch {
    /* storage may be unavailable */
  }
  if (params.has("token")) {
    params.delete("token");
    const rest = params.toString();
    history.replaceState(null, "", location.pathname + (rest ? `?${rest}` : "") + location.hash);
  }
  return token;
}

let token: string | null = null;

export function setToken(value: string | null): void {
  token = value;
}

export function getToken(): string | null {
  return token;
}

export function wsUrl(): string {
  const scheme = location.protocol === "https:" ? "wss" : "ws";
  return `${scheme}://${location.host}/ws?token=${encodeURIComponent(token ?? "")}`;
}

export class ApiError extends Error {
  status: number;
  constructor(status: number, message: string) {
    super(message);
    this.status = status;
  }
}

async function call<T>(method: "GET" | "POST", path: string, query?: Record<string, string | undefined>, body?: unknown): Promise<T> {
  const url = new URL(path, location.origin);
  for (const [key, value] of Object.entries(query ?? {})) {
    if (value !== undefined && value !== null) url.searchParams.set(key, value);
  }
  const headers: Record<string, string> = { Authorization: `Bearer ${token ?? ""}` };
  if (body !== undefined) headers["Content-Type"] = "application/json";
  const response = await fetch(url, { method, headers, body: body === undefined ? undefined : JSON.stringify(body) });
  const payload = (await response.json().catch(() => ({}))) as { error?: string };
  if (!response.ok) throw new ApiError(response.status, payload.error ?? `${response.status} ${response.statusText}`);
  return payload as T;
}

export const api = {
  info: () => call<ServerInfo>("GET", "/api/info"),
  plugins: () => call<PluginStatus>("GET", "/api/plugins"),
  history: (session: string, cwd: string) => call<HistoryResponse>("GET", "/api/history", { session, cwd }),
  commands: () => call<CommandsResponse>("GET", "/api/commands"),
  files: (q: string, cwd?: string, limit = 60) => call<FilesResponse>("GET", "/api/files", { q, cwd, limit: String(limit) }),
  tasks: () => call<TasksResponse>("GET", "/api/tasks"),
  skills: () => call<SkillsResponse>("GET", "/api/skills"),
  agents: () => call<AgentsResponse>("GET", "/api/agents"),
  mcp: () => call<McpStatus>("GET", "/api/mcp"),
  models: () => call<ModelsResponse>("GET", "/api/models"),
  usage: (session: string, cwd: string) => call<UsageResponse>("GET", "/api/usage", { session, cwd }),
  rewindList: (session: string, cwd: string) => call<RewindResponse>("GET", "/api/rewind", { session, cwd }),
  rewind: (body: { sessionId: string; cwd: string; uuid: string; mode: "conversation" | "files" | "both" }) =>
    call<ActionResult>("POST", "/api/rewind", undefined, body),
  taskAction: (body: { id: string; action: "cancel" | "dismiss" }) =>
    call<{ ok: boolean; message: string }>("POST", "/api/tasks", undefined, body),
  mcpAction: (body: { name: string; action: "reconnect" | "disconnect" }) =>
    call<{ ok: boolean; message: string }>("POST", "/api/mcp", undefined, body),
  compact: (body: { sessionId: string; instructions?: string }) =>
    call<{ ok: boolean; message: string }>("POST", "/api/compact", undefined, body),
};

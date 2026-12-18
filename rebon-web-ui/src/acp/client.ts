/* A JSON-RPC 2.0 client over one WebSocket, speaking ACP to `rebon serve`.
 *
 * The server side is a multiplexer: every tab is a client, requests are
 * renumbered on the way in and routed back, `session/update` is broadcast,
 * and `session/request_permission` is broadcast with first-answer-wins.
 * This client therefore never assumes an update is for the session it has
 * open — the store filters — and answers a permission request at most once. */

import type { JsonRpcError } from "./types";

export type ServerRequestHandler = (method: string, id: number | string, params: unknown) => void;
export type NotificationHandler = (method: string, params: unknown) => void;

interface Waiter {
  resolve: (value: unknown) => void;
  reject: (error: JsonRpcError | Error) => void;
}

export type ConnectionState = "connecting" | "open" | "closed";

export interface AcpClientEvents {
  onState: (state: ConnectionState, detail?: string) => void;
  onNotification: NotificationHandler;
  onServerRequest: ServerRequestHandler;
  /** Fires after each successful open; the store runs `initialize` here. */
  onOpen: () => Promise<void> | void;
}

export class RpcError extends Error {
  code: number;
  data?: unknown;
  constructor(error: JsonRpcError) {
    super(error.message);
    this.code = error.code;
    this.data = error.data;
  }
}

export function describeError(err: unknown): string {
  if (!err) return "unknown error";
  if (typeof err === "string") return err;
  if (err instanceof RpcError) {
    return err.data !== undefined ? `${err.message} (${JSON.stringify(err.data)})` : err.message;
  }
  if (err instanceof Error) return err.message;
  const anyErr = err as { message?: string; data?: unknown };
  if (anyErr.message) return anyErr.message + (anyErr.data !== undefined ? ` (${JSON.stringify(anyErr.data)})` : "");
  try {
    return JSON.stringify(err);
  } catch {
    return String(err);
  }
}

export class AcpClient {
  private ws: WebSocket | null = null;
  private nextId = 1;
  private pending = new Map<number, Waiter>();
  private reconnectDelay = 500;
  private reconnectTimer: number | null = null;
  private closedByUser = false;
  private answered = new Set<string>();

  constructor(
    private readonly url: () => string,
    private readonly events: AcpClientEvents,
  ) {}

  get connected(): boolean {
    return this.ws !== null && this.ws.readyState === WebSocket.OPEN;
  }

  connect(): void {
    this.closedByUser = false;
    if (this.reconnectTimer !== null) {
      window.clearTimeout(this.reconnectTimer);
      this.reconnectTimer = null;
    }
    this.events.onState("connecting");
    let ws: WebSocket;
    try {
      ws = new WebSocket(this.url());
    } catch (err) {
      this.events.onState("closed", describeError(err));
      this.scheduleReconnect();
      return;
    }
    this.ws = ws;
    ws.onopen = async () => {
      this.reconnectDelay = 500;
      this.events.onState("open");
      try {
        await this.events.onOpen();
      } catch (err) {
        this.events.onState("open", `startup failed: ${describeError(err)}`);
      }
    };
    ws.onmessage = (event) => this.onMessage(String(event.data));
    ws.onclose = (event) => {
      if (this.ws !== ws) return;
      this.ws = null;
      for (const waiter of this.pending.values()) waiter.reject(new Error("connection closed"));
      this.pending.clear();
      const detail = event.code === 1008 || event.code === 4001 ? "unauthorized" : undefined;
      this.events.onState("closed", detail);
      if (!this.closedByUser) this.scheduleReconnect();
    };
    ws.onerror = () => {
      /* onclose follows */
    };
  }

  close(): void {
    this.closedByUser = true;
    if (this.reconnectTimer !== null) {
      window.clearTimeout(this.reconnectTimer);
      this.reconnectTimer = null;
    }
    this.ws?.close();
    this.ws = null;
  }

  /** Reconnect now rather than waiting out the backoff. */
  reconnectNow(): void {
    if (this.connected) return;
    this.reconnectDelay = 500;
    this.connect();
  }

  private scheduleReconnect(): void {
    if (this.reconnectTimer !== null) return;
    const delay = this.reconnectDelay;
    this.reconnectDelay = Math.min(this.reconnectDelay * 2, 10_000);
    this.reconnectTimer = window.setTimeout(() => {
      this.reconnectTimer = null;
      this.connect();
    }, delay);
  }

  get nextReconnectDelay(): number {
    return this.reconnectDelay;
  }

  private sendRaw(value: unknown): void {
    if (!this.ws || this.ws.readyState !== WebSocket.OPEN) throw new Error("not connected");
    this.ws.send(JSON.stringify(value));
  }

  request<T = unknown>(method: string, params?: unknown): Promise<T> {
    return new Promise<T>((resolve, reject) => {
      const id = this.nextId++;
      this.pending.set(id, { resolve: resolve as (value: unknown) => void, reject });
      try {
        this.sendRaw({ jsonrpc: "2.0", id, method, params });
      } catch (err) {
        this.pending.delete(id);
        reject(err instanceof Error ? err : new Error(String(err)));
      }
    });
  }

  notify(method: string, params?: unknown): void {
    this.sendRaw({ jsonrpc: "2.0", method, params });
  }

  /** Answer a server request. Returns false when this client already answered it. */
  respond(id: number | string, result: unknown): boolean {
    const key = String(id);
    if (this.answered.has(key)) return false;
    this.answered.add(key);
    if (this.answered.size > 500) {
      const oldest = this.answered.values().next().value;
      if (oldest !== undefined) this.answered.delete(oldest);
    }
    this.sendRaw({ jsonrpc: "2.0", id, result });
    return true;
  }

  respondError(id: number | string, code: number, message: string): void {
    this.sendRaw({ jsonrpc: "2.0", id, error: { code, message } });
  }

  private onMessage(text: string): void {
    let msg: { id?: number | string | null; method?: string; params?: unknown; result?: unknown; error?: JsonRpcError };
    try {
      msg = JSON.parse(text);
    } catch {
      return;
    }
    const hasId = msg.id !== undefined && msg.id !== null;
    if (msg.method && hasId) {
      this.events.onServerRequest(msg.method, msg.id as number | string, msg.params);
      return;
    }
    if (msg.method) {
      this.events.onNotification(msg.method, msg.params);
      return;
    }
    if (hasId && typeof msg.id === "number") {
      const waiter = this.pending.get(msg.id);
      if (!waiter) return;
      this.pending.delete(msg.id);
      if (msg.error) waiter.reject(new RpcError(msg.error));
      else waiter.resolve(msg.result);
    }
  }
}

/* Slash commands on the web surface.
 *
 * The catalog (`crates/rebon-slash-commands`) says what a command *is*; this
 * file says what the page does with it. Some run entirely here (open a
 * panel, switch the theme), some become an ACP call (`/model x` →
 * `session/set_config_option`), and the read-only ones the server answers
 * itself (`/status`, `/cost`, …) go through `session/prompt` unchanged. A
 * name that is not a built-in is looked up in the catalog the server sent —
 * a skill or a plugin command — and sent as the prompt it expands to. */

import type { SlashCommand } from "./acp/types";
import { api } from "./api";
import { describeError, useStore, type Panel } from "./store";

export interface ParsedCommand {
  name: string;
  args: string;
}

export function parseSlash(text: string): ParsedCommand | null {
  const line = text.trim();
  if (line.includes("\n") || !line.startsWith("/") || line.length < 2) return null;
  const rest = line.slice(1);
  const match = rest.match(/^(\S+)\s*(.*)$/s);
  if (!match) return null;
  return { name: match[1], args: match[2].trim() };
}

/** Commands that go to the model / server as-is. */
const SERVER_COMMANDS = new Set(["status", "cost", "context", "memory", "hooks", "doctor", "ultrawork", "ulw"]);

const PANEL_COMMANDS: Record<string, Panel> = {
  help: "help",
  tasks: "tasks",
  bg: "tasks",
  rewind: "rewind",
  checkpoint: "rewind",
  settings: "settings",
  skills: "skills",
  agents: "agents",
  plugin: "plugins",
  plugins: "plugins",
  shortcuts: "shortcuts",
  permissions: "settings",
  runtime: "plugins",
  workflows: "tasks",
};

export type CommandOutcome =
  | { kind: "handled" }
  | { kind: "prompt"; text: string; meta?: Record<string, unknown>; plain?: boolean }
  | { kind: "unknown"; name: string };

/** Server reports come back as preformatted text, not Markdown. */
const PLAIN_REPLY = new Set(["status", "cost", "context", "memory", "hooks", "doctor", "mcp"]);

export function findCommand(catalog: SlashCommand[], name: string): SlashCommand | undefined {
  const lower = name.toLowerCase();
  return catalog.find((c) => c.name.toLowerCase() === lower || (c.aliases ?? []).some((a) => a.toLowerCase() === lower));
}

export async function runSlash(text: string): Promise<CommandOutcome> {
  const parsed = parseSlash(text);
  if (!parsed) return { kind: "prompt", text };
  const store = useStore.getState();
  const name = parsed.name.toLowerCase();
  const args = parsed.args;

  if (PANEL_COMMANDS[name] && !(name === "agents" && args)) {
    store.openPanel(PANEL_COMMANDS[name], args || null);
    return { kind: "handled" };
  }

  switch (name) {
    case "new":
    case "clear":
      await store.newSession();
      return { kind: "handled" };
    case "stop":
      store.cancelTurn();
      return { kind: "handled" };
    case "theme": {
      const order = ["system", "light", "dark"] as const;
      const requested = order.find((t) => t === args.toLowerCase());
      const next = requested ?? order[(order.indexOf(store.theme) + 1) % order.length];
      store.setTheme(next);
      store.addSystem(`Theme → ${next}`);
      return { kind: "handled" };
    }
    case "model": {
      if (!args || args === "list") {
        store.openPanel("models");
        return { kind: "handled" };
      }
      await store.setConfigOption("model", args).catch(() => undefined);
      return { kind: "handled" };
    }
    case "effort": {
      const option = store.configOptions.find((o) => o.id === "effort" || o.id === "reasoning_effort");
      if (!option) {
        store.addSystem("This session's agent exposes no effort option. Set `--effort` when starting `rebon serve`, or pick a model profile that carries one.", "warn");
        return { kind: "handled" };
      }
      if (!args) {
        store.addSystem(`Effort: **${option.currentValue}** (options: ${option.options.map((o) => o.value).join(", ")})`, "info", true);
        return { kind: "handled" };
      }
      await store.setConfigOption(option.id, args).catch(() => undefined);
      return { kind: "handled" };
    }
    case "agent":
    case "backend": {
      const optionId = store.info?.agentConfigOption ?? "agent";
      const option = store.configOptions.find((o) => o.id === optionId);
      if (!args || args === "list") {
        const lines = (option?.options ?? store.info?.agents?.map((a) => ({ value: a.id, name: a.label })) ?? [])
          .map((o) => `- \`${o.value}\` — ${o.name}${option?.currentValue === o.value ? " **(current)**" : ""}`)
          .join("\n");
        store.addSystem(`Agents this session can run on:\n${lines || "_none_"}\n\nUse \`/agent <id>\` to switch, or the Agent selector at the top.`, "info", true);
        return { kind: "handled" };
      }
      if (args === "reconnect") {
        store.addSystem("Reconnecting an agent CLI is done by switching to it again: `/agent <id>`.", "info", true);
        return { kind: "handled" };
      }
      await store.setConfigOption(optionId, args).catch(() => undefined);
      return { kind: "handled" };
    }
    case "mcp":
      if (!args) {
        store.openPanel("mcp");
        return { kind: "handled" };
      }
      return { kind: "prompt", text, plain: true };
    case "compact": {
      if (!store.sessionId) {
        store.toast("Open a session first.");
        return { kind: "handled" };
      }
      try {
        const result = await api.compact({ sessionId: store.sessionId, instructions: args || undefined });
        store.addSystem(result.message);
      } catch (err) {
        store.addSystem(`Compact: ${describeError(err)}`, "error");
      }
      return { kind: "handled" };
    }
    case "prune":
    case "review":
    case "ultraplan":
    case "grill":
      store.addSystem(`\`/${name}\` runs in the terminal; the page has no ${name === "prune" ? "pruning controls" : "planning workflow"} of its own yet.`, "warn", true);
      return { kind: "handled" };
    case "provider":
    case "profile":
    case "onboarding":
    case "migrate":
    case "update":
    case "devices":
    case "automation":
    case "ceo": {
      store.addSystem(`\`/${name}\` changes local configuration and runs in the terminal: run \`rebon\` in this workspace and use it there. The page picks the change up on the next \`rebon serve\`.`, "warn", true);
      return { kind: "handled" };
    }
    default:
      break;
  }

  if (SERVER_COMMANDS.has(name)) return { kind: "prompt", text, plain: PLAIN_REPLY.has(name) };

  const catalog = store.catalog.length ? store.catalog : store.serverCommands;
  const known = findCommand(catalog, parsed.name);
  if (known?.category === "skill") {
    // A skill runs as the Skill tool call the terminal would make, with the
    // typed line as the user's message; the server reads it from `_meta`.
    return {
      kind: "prompt",
      text,
      meta: { rebon: { skillInvocations: [{ skill: known.name, args: args || undefined }] } },
    };
  }
  if (known) return { kind: "prompt", text };
  return { kind: "unknown", name: parsed.name };
}

/** The commands a picker offers for the typed prefix, best first. */
export function filterCommands(catalog: SlashCommand[], query: string, limit = 12): SlashCommand[] {
  const q = query.toLowerCase();
  const scored = catalog
    .map((command) => {
      const names = [command.name, ...(command.aliases ?? [])].map((n) => n.toLowerCase());
      let score = -1;
      if (!q) score = 1;
      else if (names.some((n) => n === q)) score = 100;
      else if (names.some((n) => n.startsWith(q))) score = 50;
      else if (names.some((n) => n.includes(q))) score = 20;
      else if (command.description.toLowerCase().includes(q)) score = 5;
      return { command, score };
    })
    .filter((entry) => entry.score >= 0);
  if (q) scored.sort((a, b) => b.score - a.score);
  return scored.slice(0, limit).map((entry) => entry.command);
}

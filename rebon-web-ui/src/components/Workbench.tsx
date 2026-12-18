import { useEffect, useState, type ReactNode } from "react";

import type { AgentsResponse, McpStatus, PluginStatus, RewindResponse, SkillsResponse, TasksResponse, UsageResponse } from "../acp/types";
import { api } from "../api";
import { Icon } from "../icons";
import { useT, type Dict } from "../i18n";
import { describeError, selectTurnActive, useStore, type WorkbenchTab } from "../store";

const TABS: Array<{ key: WorkbenchTab; label: (t: Dict) => string; icon: ReactNode }> = [
  { key: "plan", label: (t) => t.wbPlan, icon: <Icon.list /> },
  { key: "tasks", label: (t) => t.wbTasks, icon: <Icon.kanban /> },
  { key: "skills", label: (t) => t.wbSkills, icon: <Icon.book /> },
  { key: "agents", label: (t) => t.wbAgents, icon: <Icon.branch /> },
  { key: "mcp", label: (t) => t.wbMcp, icon: <Icon.globe /> },
  { key: "plugins", label: (t) => t.wbPlugins, icon: <Icon.cpu /> },
  { key: "status", label: (t) => t.wbStatus, icon: <Icon.gauge /> },
  { key: "rewind", label: (t) => t.wbRewind, icon: <Icon.rewind /> },
  { key: "models", label: (t) => t.wbModels, icon: <Icon.spark /> },
  { key: "help", label: (t) => t.wbHelp, icon: <Icon.terminal /> },
  { key: "shortcuts", label: (t) => t.wbShortcuts, icon: <Icon.keyboard /> },
];

function useLoad<T>(loader: () => Promise<T>, deps: unknown[] = []): { data: T | null; error: string | null; reload: () => void; loading: boolean } {
  const [data, setData] = useState<T | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [loading, setLoading] = useState(true);
  const [tick, setTick] = useState(0);
  useEffect(() => {
    let cancelled = false;
    setLoading(true);
    loader()
      .then((result) => {
        if (!cancelled) {
          setData(result);
          setError(null);
        }
      })
      .catch((err) => {
        if (!cancelled) setError(describeError(err));
      })
      .finally(() => {
        if (!cancelled) setLoading(false);
      });
    return () => {
      cancelled = true;
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [tick, ...deps]);
  return { data, error, loading, reload: () => setTick((n) => n + 1) };
}

function Loading({ error, loading, children }: { error: string | null; loading: boolean; children: ReactNode }) {
  const t = useT();
  if (error) return <p className="intro">{t.couldNotLoad(error)}</p>;
  if (loading) return <p className="intro">{t.loading}</p>;
  return <>{children}</>;
}

// --- plan -----------------------------------------------------------------------------

function PlanTab() {
  const t = useT();
  const plan = useStore((s) => s.plan);
  const done = plan.filter((e) => e.status === "completed").length;
  return (
    <>
      <div className="h-row">
        <span className="h-title">{t.plan}</span>
        {plan.length > 0 && (
          <span className="h-prog">
            {done} / {plan.length}
          </span>
        )}
      </div>
      {plan.length === 0 && <p className="intro">—</p>}
      {plan.map((entry, index) => {
        const cls = entry.status === "completed" ? "done" : entry.status === "in_progress" ? "active" : "";
        return (
          <div key={index} className={`plan-step ${cls}`}>
            <span className={`plan-mark ${cls}`}>{entry.status === "completed" ? <Icon.check /> : entry.status === "in_progress" ? <i /> : null}</span>
            <span className="pt">{entry.content}</span>
          </div>
        );
      })}
    </>
  );
}

// --- plugins --------------------------------------------------------------------------

function PluginsTab() {
  const t = useT();
  const info = useStore((s) => s.info);
  const { data, error, loading, reload } = useLoad<PluginStatus>(() => api.plugins());
  const chip = (ok: boolean | undefined, yes: string, no: string) => <span className={`chip ${ok ? "ok" : "warn"}`}>{ok ? yes : no}</span>;
  return (
    <Loading error={error} loading={loading}>
      {data && (
        <>
          <div className="h-row">
            <span className="h-title">{t.pluginPlane}</span>
            <button className="btn sm ghost" onClick={reload}>
              {t.refresh}
            </button>
          </div>
          <div className="kv">
            <span className="k">{t.host}</span>
            <span className="v">{data.host ?? ""}</span>
            <span className="k">{t.composition}</span>
            <span className="v">{chip(data.plane?.running, `${t.runningState}${data.plane?.generation != null ? ` · ${t.generation} ${data.plane.generation}` : ""}`, t.notRunning)}</span>
            <span className="k">{t.nodeRuntime}</span>
            <span className="v">{data.runtime?.resolved ? `${data.runtime.resolved.version} (${data.runtime.resolved.origin}) — ${data.runtime.resolved.executable}` : data.runtime?.problem || t.none}</span>
            <span className="k">{t.supported}</span>
            <span className="v">{data.runtime?.supported ?? ""}</span>
            {data.runtime?.outOfRange && (
              <>
                <span className="k">{t.outOfRange}</span>
                <span className="v">
                  {data.runtime.outOfRange.version} · {data.runtime.outOfRange.executable}
                </span>
              </>
            )}
          </div>
          {data.plane?.refusal && <pre>{data.plane.refusal}</pre>}
          {data.plane?.problem && <pre>{data.plane.problem}</pre>}
          <h3>{t.entries}</h3>
          {!data.entries?.length ? (
            <p className="intro">{t.noEntries}</p>
          ) : (
            <table>
              <thead>
                <tr>
                  <th>{t.entry}</th>
                  <th>{t.state}</th>
                  <th>{t.provides}</th>
                </tr>
              </thead>
              <tbody>
                {data.entries.map((entry) => (
                  <tr key={entry.id}>
                    <td>
                      <div className="mono">{entry.id}</div>
                      <div className="faint small">
                        {entry.root}/{entry.entry}
                      </div>
                    </td>
                    <td>{chip(entry.loaded, t.loaded, t.notLoaded)}</td>
                    <td>
                      {[entry.tools?.length ? `tools: ${entry.tools.join(", ")}` : "", entry.services?.length ? `services: ${entry.services.join(", ")}` : "", entry.llmProviders?.length ? `providers: ${entry.llmProviders.join(", ")}` : ""]
                        .filter(Boolean)
                        .join(" · ") || "—"}
                    </td>
                  </tr>
                ))}
              </tbody>
            </table>
          )}
          {data.skipped?.length ? (
            <>
              <h3>{t.skipped}</h3>
              <pre>{data.skipped.join("\n")}</pre>
            </>
          ) : null}
          <h3>{t.loops}</h3>
          <table>
            <thead>
              <tr>
                <th>{t.loop}</th>
                <th>{t.backend}</th>
                <th>{t.model}</th>
                <th>{t.state}</th>
              </tr>
            </thead>
            <tbody>
              {(data.loops ?? []).map((loop) => (
                <tr key={loop.id}>
                  <td>{loop.label}</td>
                  <td className="mono">{loop.backendId}</td>
                  <td>{loop.configured ? `${loop.provider}/${loop.model}` : "—"}</td>
                  <td>{!loop.bundled ? <span className="chip warn">{t.notBundled}</span> : loop.switchable ? <span className="chip ok">{t.switchable}</span> : <span className="chip warn">{t.configureLoop(loop.id)}</span>}</td>
                </tr>
              ))}
            </tbody>
          </table>
          <h3>{t.switchableAgents}</h3>
          {(info?.agents ?? []).map((agent) => (
            <div key={agent.id} className="row" style={{ padding: "3px 0" }}>
              <span className="mono small">{agent.id}</span>
              <span className="muted small">— {agent.label}</span>
            </div>
          ))}
          <p className="intro" style={{ marginTop: 8 }}>
            {t.switchHint}
          </p>
        </>
      )}
    </Loading>
  );
}

// --- tasks -------------------------------------------------------------------------------

function TasksTab() {
  const t = useT();
  const { data, error, loading, reload } = useLoad<TasksResponse>(() => api.tasks());
  const toast = useStore((s) => s.toast);
  useEffect(() => {
    const handle = window.setInterval(reload, 4000);
    return () => window.clearInterval(handle);
  }, [reload]);
  const act = async (id: string, action: "cancel" | "dismiss") => {
    try {
      const result = await api.taskAction({ id, action });
      toast(result.message);
      reload();
    } catch (err) {
      toast(describeError(err), "error");
    }
  };
  return (
    <Loading error={error} loading={loading && !data}>
      <div className="h-row">
        <span className="h-title">{t.wbTasks}</span>
        <button className="btn sm ghost" onClick={reload}>
          {t.refresh}
        </button>
      </div>
      <p className="intro">{t.tasksIntro}</p>
      {data && data.tasks.length === 0 && <p className="intro">{t.noTasks}</p>}
      {data?.tasks.map((task) => {
        const live = task.status === "running" || task.status === "pending";
        return (
          <div key={task.id} className="item-card">
            <div className="row between">
              <span className="it">{task.title || task.id}</span>
              <span className="row">
                <span className="chip">{task.kind}</span>
                <span className={`chip ${live ? "accent" : task.status === "failed" ? "err" : task.status === "completed" ? "ok" : ""}`}>{task.status}</span>
              </span>
            </div>
            {task.description && <div className="id">{task.description}</div>}
            <div className="im">{task.id}</div>
            {task.error && <pre className="error">{task.error}</pre>}
            {task.output && (
              <details>
                <summary className="faint small">{t.toolOutput}</summary>
                <pre>{task.output}</pre>
              </details>
            )}
            <div className="row" style={{ marginTop: 6 }}>
              {live ? (
                <button className="btn sm" onClick={() => act(task.id, "cancel")}>
                  {t.cancel}
                </button>
              ) : (
                <button className="btn sm ghost" onClick={() => act(task.id, "dismiss")}>
                  {t.dismiss}
                </button>
              )}
            </div>
          </div>
        );
      })}
    </Loading>
  );
}

// --- skills / agents ------------------------------------------------------------------------

function SkillsTab() {
  const t = useT();
  const { data, error, loading } = useLoad<SkillsResponse>(() => api.skills());
  const setDraft = useStore((s) => s.setDraft);
  return (
    <Loading error={error} loading={loading}>
      <div className="h-row">
        <span className="h-title">{t.wbSkills}</span>
      </div>
      <p className="intro">{t.skillsIntro}</p>
      {data?.skills.length === 0 && <p className="intro">{t.noSkills}</p>}
      {data?.skills.map((skill) => (
        <div key={`${skill.source}:${skill.name}`} className="item-card">
          <div className="row between">
            <span className="it">/{skill.name}</span>
            <span className="row">
              <span className="chip">{skill.source}</span>
              {!skill.enabled && <span className="chip warn">{t.disabled}</span>}
              {skill.userInvocable !== false && skill.enabled && (
                <button
                  className="btn sm"
                  onClick={() => {
                    setDraft(`/${skill.name} `);
                    document.getElementById("composer-input")?.focus();
                  }}
                >
                  {t.use}
                </button>
              )}
            </span>
          </div>
          <div className="id">{skill.description}</div>
          {skill.path && <div className="im">{skill.path}</div>}
        </div>
      ))}
    </Loading>
  );
}

function AgentsTab() {
  const t = useT();
  const { data, error, loading } = useLoad<AgentsResponse>(() => api.agents());
  return (
    <Loading error={error} loading={loading}>
      <div className="h-row">
        <span className="h-title">{t.wbAgents}</span>
      </div>
      <p className="intro">{t.agentsIntro}</p>
      {data?.agents.length === 0 && <p className="intro">{t.noAgents}</p>}
      {data?.agents.map((agent) => (
        <div key={`${agent.source}:${agent.name}`} className="item-card">
          <div className="row between">
            <span className="it">{agent.name}</span>
            <span className="row">
              <span className="chip">{agent.source}</span>
              {agent.model && <span className="chip accent">{agent.model}</span>}
            </span>
          </div>
          <div className="id">{agent.description}</div>
          {agent.tools && agent.tools.length > 0 && <div className="im">tools: {agent.tools.join(", ")}</div>}
        </div>
      ))}
    </Loading>
  );
}

// --- mcp ------------------------------------------------------------------------------------

function McpTab() {
  const t = useT();
  const { data, error, loading, reload } = useLoad<McpStatus>(() => api.mcp());
  const toast = useStore((s) => s.toast);
  const act = async (name: string, action: "reconnect" | "disconnect") => {
    try {
      const result = await api.mcpAction({ name, action });
      toast(result.message);
      reload();
    } catch (err) {
      toast(describeError(err), "error");
    }
  };
  return (
    <Loading error={error} loading={loading}>
      <div className="h-row">
        <span className="h-title">{t.wbMcp}</span>
        <button className="btn sm ghost" onClick={reload}>
          {t.refresh}
        </button>
      </div>
      <p className="intro">{t.mcpIntro}</p>
      {data?.problem && <pre>{data.problem}</pre>}
      {data?.servers.length === 0 && <p className="intro">{t.noMcp}</p>}
      {data?.servers.map((server) => (
        <div key={server.name} className="item-card">
          <div className="row between">
            <span className="it">{server.name}</span>
            <span className="row">
              {server.transport && <span className="chip">{server.transport}</span>}
              <span className={`chip ${server.status === "connected" ? "ok" : server.status === "failed" ? "err" : "warn"}`}>{server.status}</span>
            </span>
          </div>
          {server.error && <pre className="error">{server.error}</pre>}
          <div className="im">{server.tools.length ? server.tools.join(", ") : t.noTools}</div>
          <div className="row" style={{ marginTop: 6 }}>
            <button className="btn sm" onClick={() => act(server.name, "reconnect")}>
              {t.reconnect}
            </button>
            {server.status === "connected" && (
              <button className="btn sm ghost" onClick={() => act(server.name, "disconnect")}>
                {t.disconnect}
              </button>
            )}
          </div>
        </div>
      ))}
    </Loading>
  );
}

// --- status ------------------------------------------------------------------------------------

function StatusTab() {
  const t = useT();
  const sessionId = useStore((s) => s.sessionId);
  const cwd = useStore((s) => s.cwd);
  const info = useStore((s) => s.info);
  const configOptions = useStore((s) => s.configOptions);
  const usageLive = useStore((s) => s.usage);
  const sendPrompt = useStore((s) => s.sendPrompt);
  const turnActive = useStore(selectTurnActive);
  const { data, error, loading } = useLoad<UsageResponse | null>(() => (sessionId ? api.usage(sessionId, cwd) : Promise.resolve(null)), [sessionId]);
  const value = (id: string) => configOptions.find((o) => o.id === id)?.currentValue ?? "—";
  return (
    <>
      <div className="h-row">
        <span className="h-title">{t.server}</span>
      </div>
      <div className="kv">
        <span className="k">{t.version}</span>
        <span className="v">{info?.version ?? "—"}</span>
        <span className="k">{t.workspace}</span>
        <span className="v mono">{info?.cwd ?? "—"}</span>
        <span className="k">{t.provider}</span>
        <span className="v">{info?.provider ?? "—"}</span>
        <span className="k">{t.defaultModel}</span>
        <span className="v">{info?.model ?? "—"}</span>
        <span className="k">{t.webUi}</span>
        <span className="v">{info?.webUi ? `${info.webUi.source}${info.webUi.path ? ` · ${info.webUi.path}` : ""}` : "—"}</span>
      </div>
      <h3>{t.session}</h3>
      {!sessionId ? (
        <p className="intro">{t.openSessionFirst}</p>
      ) : (
        <div className="kv">
          <span className="k">{t.id}</span>
          <span className="v mono">{sessionId}</span>
          <span className="k">{t.agent}</span>
          <span className="v">{value(info?.agentConfigOption ?? "agent")}</span>
          <span className="k">{t.model}</span>
          <span className="v">{value("model")}</span>
          <span className="k">{t.permissions}</span>
          <span className="v">{value("permissions")}</span>
          <span className="k">{t.thisTurn}</span>
          <span className="v">
            ↑{usageLive.input.toLocaleString()} ↓{usageLive.output.toLocaleString()}
          </span>
          <span className="k">{t.totals}</span>
          <span className="v">
            {loading ? t.loading : error ? error : data ? `↑${data.inputTokens.toLocaleString()} ↓${data.outputTokens.toLocaleString()}` : "—"}
          </span>
          {data?.messages !== undefined && (
            <>
              <span className="k">{t.messages}</span>
              <span className="v">{data.messages}</span>
            </>
          )}
          {data?.durationMs != null && (
            <>
              <span className="k">{t.duration}</span>
              <span className="v">
                {Math.round(data.durationMs / 60000)} {t.minutes}
              </span>
            </>
          )}
          <span className="k">{t.note}</span>
          <span className="v faint">{t.usageNote}</span>
        </div>
      )}
      <h3>{t.reports}</h3>
      <p className="intro">{t.reportsIntro}</p>
      <div className="row">
        {["/status", "/cost", "/context", "/memory", "/mcp", "/hooks", "/doctor"].map((command) => (
          <button key={command} className="btn sm" disabled={!sessionId || turnActive} onClick={() => void sendPrompt(command, [], { plain: true })}>
            {command}
          </button>
        ))}
      </div>
    </>
  );
}

// --- rewind ------------------------------------------------------------------------------------

function RewindTab() {
  const t = useT();
  const sessionId = useStore((s) => s.sessionId);
  const cwd = useStore((s) => s.cwd);
  const toast = useStore((s) => s.toast);
  const openSession = useStore((s) => s.openSession);
  const turnActive = useStore(selectTurnActive);
  const [busy, setBusy] = useState(false);
  const { data, error, loading, reload } = useLoad<RewindResponse | null>(() => (sessionId ? api.rewindList(sessionId, cwd) : Promise.resolve(null)), [sessionId]);
  if (!sessionId) return <p className="intro">{t.openSessionFirst}</p>;
  const run = async (uuid: string) => {
    if (!window.confirm(t.rewindConfirm)) return;
    setBusy(true);
    try {
      const result = await api.rewind({ sessionId, cwd, uuid, mode: "conversation" });
      toast(result.message, result.ok ? "info" : "error");
      if (result.ok) {
        await openSession(sessionId);
        if (result.prefillPrompt) useStore.getState().setDraft(result.prefillPrompt);
      } else reload();
    } catch (err) {
      toast(describeError(err), "error");
    } finally {
      setBusy(false);
    }
  };
  return (
    <Loading error={error} loading={loading}>
      <div className="h-row">
        <span className="h-title">{t.wbRewind}</span>
      </div>
      <p className="intro">{t.rewindIntro}</p>
      <p className="intro faint">{t.rewindFilesNote}</p>
      {turnActive && <p className="intro">{t.rewindStopFirst}</p>}
      {data?.checkpoints.length === 0 && <p className="intro">{t.noCheckpoints}</p>}
      {data?.checkpoints
        .slice()
        .reverse()
        .map((checkpoint) => (
          <div key={checkpoint.uuid} className="item-card">
            <div className="row between">
              <span className="it">#{checkpoint.index}</span>
              <span className="row">
                {checkpoint.timestamp && <span className="faint small mono">{new Date(checkpoint.timestamp).toLocaleString()}</span>}
                <button className="btn sm" disabled={busy || turnActive || !data?.supported} onClick={() => run(checkpoint.uuid)}>
                  {t.rewindHere}
                </button>
              </span>
            </div>
            <div className="id">{checkpoint.preview}</div>
          </div>
        ))}
    </Loading>
  );
}

// --- models / help / shortcuts ---------------------------------------------------------------------

function ModelsTab() {
  const t = useT();
  const { data, error, loading } = useLoad(() => api.models());
  const configOptions = useStore((s) => s.configOptions);
  const setConfigOption = useStore((s) => s.setConfigOption);
  const sessionId = useStore((s) => s.sessionId);
  const current = configOptions.find((o) => o.id === "model")?.currentValue;
  const [custom, setCustom] = useState("");
  const pick = (id: string) => void setConfigOption("model", id).catch(() => undefined);
  return (
    <Loading error={error} loading={loading}>
      <div className="h-row">
        <span className="h-title">{t.wbModels}</span>
      </div>
      <p className="intro">{t.modelsIntro(data?.provider ?? "—")}</p>
      {data?.models.map((model) => (
        <div key={model.id} className="item-card">
          <div className="row between">
            <span className="it mono">{model.id}</span>
            {current === model.id ? (
              <span className="chip ok">{t.current}</span>
            ) : (
              <button className="btn sm" disabled={!sessionId} onClick={() => pick(model.id)}>
                {t.use}
              </button>
            )}
          </div>
        </div>
      ))}
      <h3>{t.other}</h3>
      <div className="row">
        <input type="text" className="mono" placeholder={t.modelId} value={custom} onChange={(event) => setCustom(event.target.value)} style={{ flex: 1 }} />
        <button className="btn sm primary" disabled={!custom.trim() || !sessionId} onClick={() => pick(custom.trim())}>
          {t.use}
        </button>
      </div>
    </Loading>
  );
}

function HelpTab() {
  const t = useT();
  const catalog = useStore((s) => s.catalog);
  const serverCommands = useStore((s) => s.serverCommands);
  const commands = catalog.length ? catalog : serverCommands;
  const setDraft = useStore((s) => s.setDraft);
  const groups = new Map<string, typeof commands>();
  for (const command of commands) {
    const key = command.category ?? "command";
    groups.set(key, [...(groups.get(key) ?? []), command]);
  }
  return (
    <>
      <div className="h-row">
        <span className="h-title">{t.wbHelp}</span>
      </div>
      <p className="intro">{t.helpIntro}</p>
      {Array.from(groups.entries()).map(([category, list]) => (
        <div key={category}>
          <h3>{category === "command" ? t.helpCommands : category === "skill" ? t.helpSkills : t.helpAgents}</h3>
          {list.map((command) => (
            <div key={command.name} className="cmd-row">
              <button
                className="cmd"
                onClick={() => {
                  setDraft(`/${command.name}${command.input?.hint ? " " : ""}`);
                  document.getElementById("composer-input")?.focus();
                }}
              >
                /{command.name}
                {command.input?.hint ? <span className="hint"> {command.input.hint}</span> : null}
              </button>
              <span className="muted">
                {command.description}
                {command.aliases?.length ? <span className="faint small"> ({t.also} /{command.aliases.join(", /")})</span> : null}
              </span>
            </div>
          ))}
        </div>
      ))}
    </>
  );
}

function ShortcutsTab() {
  const t = useT();
  const rows: Array<[string, string]> = [
    ["Enter", t.keyEnter],
    ["Shift+Enter", t.keyShiftEnter],
    ["Tab", t.keyTab],
    ["↑ / ↓", t.keyArrows],
    ["Esc", t.keyEsc],
    ["Ctrl+K", t.keyCtrlK],
    ["Ctrl+/", t.keyCtrlSlash],
    ["Ctrl+,", t.keyCtrlComma],
    ["Ctrl+B", t.keyCtrlB],
    ["Ctrl+Shift+O", t.keyCtrlShiftO],
    ["⌘V / drop", t.keyPaste],
  ];
  return (
    <>
      <div className="h-row">
        <span className="h-title">{t.wbShortcuts}</span>
      </div>
      <table>
        <tbody>
          {rows.map(([key, what]) => (
            <tr key={key}>
              <td style={{ width: 140 }}>
                <kbd>{key}</kbd>
              </td>
              <td>{what}</td>
            </tr>
          ))}
        </tbody>
      </table>
    </>
  );
}

export function Workbench() {
  const t = useT();
  const panel = useStore((s) => s.panel);
  const openPanel = useStore((s) => s.openPanel);
  const toggleWorkbench = useStore((s) => s.toggleWorkbench);
  const body = (() => {
    switch (panel) {
      case "plan":
        return <PlanTab />;
      case "plugins":
        return <PluginsTab />;
      case "tasks":
        return <TasksTab />;
      case "skills":
        return <SkillsTab />;
      case "agents":
        return <AgentsTab />;
      case "mcp":
        return <McpTab />;
      case "status":
        return <StatusTab />;
      case "rewind":
        return <RewindTab />;
      case "models":
        return <ModelsTab />;
      case "help":
        return <HelpTab />;
      case "shortcuts":
        return <ShortcutsTab />;
      default:
        return null;
    }
  })();
  return (
    <aside className="workbench">
      <div className="wb-tabs">
        {TABS.map((tab) => (
          <button key={tab.key} className={`wb-tab${panel === tab.key ? " active" : ""}`} onClick={() => openPanel(tab.key)}>
            <span className="ic">{tab.icon}</span>
            <span>{tab.label(t)}</span>
          </button>
        ))}
        <span className="spacer" />
        <button className="ibtn" title={t.close} onClick={() => toggleWorkbench(false)}>
          <Icon.x />
        </button>
      </div>
      <div className="wb-body">{body}</div>
    </aside>
  );
}

import { Icon } from "../icons";
import { useT } from "../i18n";
import { selectTurnActive, useStore } from "../store";

function basename(path: string): string {
  const trimmed = path.replace(/[\\/]+$/, "");
  const parts = trimmed.split(/[\\/]/);
  return parts[parts.length - 1] || trimmed;
}

export function ChatHeader() {
  const t = useT();
  const sessionId = useStore((s) => s.sessionId);
  const title = useStore((s) => s.sessionTitle);
  const cwd = useStore((s) => s.cwd);
  const info = useStore((s) => s.info);
  const configOptions = useStore((s) => s.configOptions);
  const turnActive = useStore(selectTurnActive);
  const status = useStore((s) => s.status);
  const statusError = useStore((s) => s.statusError);
  const connection = useStore((s) => s.connection);
  const usage = useStore((s) => s.usage);
  const sidebarCollapsed = useStore((s) => s.sidebarCollapsed);
  const workbenchOpen = useStore((s) => s.workbenchOpen);
  const toggleSidebar = useStore((s) => s.toggleSidebar);
  const toggleSidebarCollapsed = useStore((s) => s.toggleSidebarCollapsed);
  const toggleWorkbench = useStore((s) => s.toggleWorkbench);
  const openPanel = useStore((s) => s.openPanel);

  const agent = configOptions.find((o) => o.id === (info?.agentConfigOption ?? "agent"));
  const agentLabel = agent?.options.find((o) => o.value === agent.currentValue)?.name ?? agent?.currentValue;
  const model = configOptions.find((o) => o.id === "model")?.currentValue ?? info?.model ?? "";
  const workspaceName = basename(cwd || info?.cwd || "");

  const statusText = statusError ? status : connection !== "open" ? (connection === "connecting" ? t.connecting : t.disconnected) : turnActive ? status || t.working : t.ready;
  const dotClass = statusError || connection === "closed" ? "off" : connection === "connecting" ? "warn" : turnActive ? "pulse" : "ok";

  return (
    <header className="chat-head">
      <div className="lead">
        <button className={`ibtn sm sidebar-expand${sidebarCollapsed ? " collapsed" : ""}`} title={t.expandSidebar} onClick={() => (window.innerWidth <= 820 ? toggleSidebar() : toggleSidebarCollapsed())}>
          <Icon.sidebar />
        </button>
        <div className="titles">
          <span className="title">{sessionId ? title || t.session : t.noSession}</span>
          <span className="sub">
            <span className={`s${turnActive ? " on" : ""}`}>
              <span className={`dot ${dotClass}`} />
              <span>{statusText}</span>
            </span>
            {sessionId && (
              <>
                <span className="s">·</span>
                <span className="s">
                  <Icon.folder />
                  {workspaceName}
                </span>
                {agentLabel && (
                  <>
                    <span className="s">·</span>
                    <span className="s">
                      <span style={{ color: "var(--accent)", display: "flex" }}>
                        <Icon.branch />
                      </span>
                      {agentLabel}
                    </span>
                  </>
                )}
                {model && (
                  <>
                    <span className="s">·</span>
                    <span className="s">{model}</span>
                  </>
                )}
              </>
            )}
          </span>
        </div>
      </div>
      <div className="actions">
        {sessionId && (usage.input > 0 || usage.output > 0) && (
          <button className="usage-pill" title={t.usage} onClick={() => openPanel("status")}>
            ↑{usage.input.toLocaleString()} ↓{usage.output.toLocaleString()}
          </button>
        )}
        <button className={`ibtn${workbenchOpen ? " active" : ""}`} title={t.toggleWorkbench} onClick={() => toggleWorkbench()}>
          <Icon.panel />
        </button>
      </div>
    </header>
  );
}

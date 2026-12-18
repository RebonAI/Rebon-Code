import { useMemo, useState } from "react";

import { isOwnedElsewhere, type SessionInfo } from "../acp/types";
import { Icon } from "../icons";
import { useT } from "../i18n";
import { useStore, type Accent, type Language, type Theme } from "../store";

function formatWhen(iso: string | undefined, language: Language): string {
  if (!iso) return "";
  const date = new Date(iso);
  if (Number.isNaN(date.getTime())) return iso;
  const diff = Date.now() - date.getTime();
  const zh = language === "zh";
  if (diff < 60_000) return zh ? "刚刚" : "now";
  if (diff < 3_600_000) return `${Math.round(diff / 60_000)} ${zh ? "分钟前" : "min"}`;
  if (diff < 86_400_000) return `${Math.round(diff / 3_600_000)} ${zh ? "小时前" : "h"}`;
  if (diff < 172_800_000) return zh ? "昨天" : "yesterday";
  if (diff < 7 * 86_400_000) return `${Math.round(diff / 86_400_000)} ${zh ? "天前" : "d"}`;
  return date.toLocaleDateString(undefined, { month: "short", day: "numeric" });
}

function basename(path: string): string {
  const trimmed = path.replace(/[\\/]+$/, "");
  const parts = trimmed.split(/[\\/]/);
  return parts[parts.length - 1] || trimmed;
}

export function Sidebar() {
  const t = useT();
  const connection = useStore((s) => s.connection);
  const sessions = useStore((s) => s.sessions);
  const sessionId = useStore((s) => s.sessionId);
  const cwd = useStore((s) => s.cwd);
  const info = useStore((s) => s.info);
  const runningTurns = useStore((s) => s.runningTurns);
  const permissions = useStore((s) => s.permissions);
  const language = useStore((s) => s.language);
  const theme = useStore((s) => s.theme);
  const panel = useStore((s) => s.panel);
  const workbenchOpen = useStore((s) => s.workbenchOpen);
  const newSession = useStore((s) => s.newSession);
  const openSession = useStore((s) => s.openSession);
  const setCwd = useStore((s) => s.setCwd);
  const openPanel = useStore((s) => s.openPanel);
  const toggleSidebar = useStore((s) => s.toggleSidebar);
  const toggleSidebarCollapsed = useStore((s) => s.toggleSidebarCollapsed);
  const setSettingsOpen = useStore((s) => s.setSettingsOpen);
  const setTheme = useStore((s) => s.setTheme);
  const reconnect = useStore((s) => s.reconnect);
  const [filter, setFilter] = useState("");
  const [projOpen, setProjOpen] = useState(false);
  const [cwdDraft, setCwdDraft] = useState("");
  const [menuOpen, setMenuOpen] = useState(false);

  const waitingSessions = useMemo(() => new Set(permissions.map((p) => p.params.sessionId)), [permissions]);

  const { active, recent } = useMemo(() => {
    const q = filter.trim().toLowerCase();
    const visible = q
      ? sessions.filter((s) => (s.title ?? "").toLowerCase().includes(q) || s.sessionId.toLowerCase().includes(q))
      : sessions;
    const active: SessionInfo[] = [];
    const recent: SessionInfo[] = [];
    for (const session of visible) {
      if (runningTurns[session.sessionId] || waitingSessions.has(session.sessionId) || session.sessionId === sessionId) active.push(session);
      else recent.push(session);
    }
    return { active, recent };
  }, [sessions, filter, runningTurns, waitingSessions, sessionId]);

  const workspaceName = basename(cwd || info?.cwd || "");
  const connClass = connection === "open" ? "on" : connection === "connecting" ? "wait" : "";
  const connTitle = connection === "open" ? t.ready : connection === "connecting" ? t.connecting : t.disconnected;

  const navActive = (tab: string) => workbenchOpen && panel === tab;

  return (
    <aside className="sidebar">
      <div className="sb-head">
        <div className="brand">
          <span className="mark">
            <Icon.spark />
          </span>
          <span>{t.brand}</span>
          <button className={`conn ${connClass}`} title={connTitle} aria-label={connTitle} onClick={reconnect} />
        </div>
        <button className="ibtn sm" title={t.collapseSidebar} onClick={() => (window.innerWidth <= 820 ? toggleSidebar(false) : toggleSidebarCollapsed())}>
          <Icon.sidebar />
        </button>
      </div>

      <div className="sb-rail">
        <div className="sb-search-row">
          <div className="nav-field">
            <span className="nf-icon">
              <Icon.search />
            </span>
            <input type="text" value={filter} placeholder={t.searchSessions} onChange={(e) => setFilter(e.target.value)} />
            {filter ? (
              <span className="nf-x" onClick={() => setFilter("")}>
                <Icon.x />
              </span>
            ) : (
              <span className="nf-hint">⌘K</span>
            )}
          </div>
          <button
            className="new-btn"
            title={t.newSessionHint}
            onClick={() => {
              void newSession();
              toggleSidebar(false);
            }}
          >
            <Icon.compose />
          </button>
        </div>
        <div className="nav-grid">
          <button className={`nav-row${navActive("tasks") ? " active" : ""}`} onClick={() => openPanel(navActive("tasks") ? null : "tasks")}>
            <span className="nr-icon">
              <Icon.kanban />
            </span>
            <span>{t.navTasks}</span>
          </button>
          <button className={`nav-row${navActive("plugins") ? " active" : ""}`} onClick={() => openPanel(navActive("plugins") ? null : "plugins")}>
            <span className="nr-icon">
              <Icon.cpu />
            </span>
            <span>{t.navPlugins}</span>
          </button>
          <button className={`nav-row${navActive("skills") ? " active" : ""}`} onClick={() => openPanel(navActive("skills") ? null : "skills")}>
            <span className="nr-icon">
              <Icon.book />
            </span>
            <span>{t.navSkills}</span>
          </button>
        </div>
      </div>

      <div className="sb-proj">
        <button
          className="proj-chip"
          title={`${t.workspaceHint} · ${cwd || info?.cwd || ""}`}
          onClick={() => {
            setCwdDraft(cwd || info?.cwd || "");
            setProjOpen(!projOpen);
          }}
        >
          <span className="pc-icon">
            <Icon.folder />
          </span>
          <span className="pc-name">{workspaceName || t.workspace}</span>
          <span className="pc-icon">
            <Icon.chevD />
          </span>
        </button>
        {projOpen && (
          <>
            <div className="scrim" onMouseDown={() => setProjOpen(false)} />
            <div className="popover proj-pop">
              <label>{t.workspace}</label>
              <input
                type="text"
                autoFocus
                spellCheck={false}
                value={cwdDraft}
                onChange={(e) => setCwdDraft(e.target.value)}
                onKeyDown={(e) => {
                  if (e.key === "Enter") {
                    const value = cwdDraft.trim();
                    if (value && value !== cwd) setCwd(value);
                    setProjOpen(false);
                  }
                  if (e.key === "Escape") setProjOpen(false);
                }}
              />
            </div>
          </>
        )}
      </div>

      <div className="sb-list">
        <div className="sb-tabs">
          <span className="sb-tab">
            <span>{t.sessions}</span>
            {sessions.length > 0 && <span className="count">{sessions.length}</span>}
          </span>
          <span className="spacer" />
          <button className="plus" title={t.newSessionHint} onClick={() => void newSession()}>
            <Icon.plus />
          </button>
        </div>

        {active.length === 0 && recent.length === 0 && <div className="sb-empty">{filter ? t.noSessionMatch : t.noSessions}</div>}

        {active.length > 0 && (
          <div className="sb-group">
            <span className="lbl">{t.groupOpen}</span>
            <span className="line" />
            <span className="cnt">{active.length}</span>
          </div>
        )}
        {active.map((session) => {
          const running = Boolean(runningTurns[session.sessionId]);
          const waiting = waitingSessions.has(session.sessionId);
          return (
            <button
              key={session.sessionId}
              className={`sess-card${session.sessionId === sessionId ? " active" : ""}`}
              title={session.sessionId}
              onClick={() => {
                void openSession(session.sessionId);
                toggleSidebar(false);
              }}
            >
              <span className="top">
                <span className="proj-icon">
                  <Icon.folder />
                </span>
                <span className="proj">{basename(session.cwd) || workspaceName}</span>
                <span className="spacer" />
                {(running || waiting) && (
                  <span className={`st${waiting && !running ? " warn" : ""}`}>
                    <span className={`dot${running ? " pulse" : " warn"}`} />
                    <span>{waiting && !running ? t.waiting : t.running}</span>
                  </span>
                )}
              </span>
              <span className="title">{session.title || session.sessionId}</span>
              <span className="foot">
                <span className="slug">{session.sessionId}</span>
                {isOwnedElsewhere(session) && (
                  <span className="owned" title={t.ownedElsewhereHint}>
                    <Icon.lock />
                    <span>{t.ownedElsewhere}</span>
                  </span>
                )}
                <span className="turns">{formatWhen(session.updatedAt, language)}</span>
              </span>
            </button>
          );
        })}

        {recent.length > 0 && (
          <div className="sb-group">
            <span className="lbl">{t.groupRecent}</span>
            <span className="line" />
            <span className="cnt">{recent.length}</span>
          </div>
        )}
        {recent.map((session) => (
          <button
            key={session.sessionId}
            className={`sess-row${session.sessionId === sessionId ? " active" : ""}${isOwnedElsewhere(session) ? " owned" : ""}`}
            title={isOwnedElsewhere(session) ? `${session.sessionId}\n${t.ownedElsewhereHint}` : session.sessionId}
            onClick={() => {
              void openSession(session.sessionId);
              toggleSidebar(false);
            }}
          >
            <span className="ri">{isOwnedElsewhere(session) ? <Icon.lock /> : <Icon.folder />}</span>
            <span className="rt">{session.title || session.sessionId}</span>
            <span className="rw">{formatWhen(session.updatedAt, language)}</span>
          </button>
        ))}
      </div>

      <div className="sb-foot">
        <button className={`account-row${menuOpen ? " open" : ""}`} onClick={() => setMenuOpen(!menuOpen)}>
          <span className="ai">
            <Icon.settings />
          </span>
          <span className="at">{t.settings}</span>
          <span className="av">{info ? `v${info.version}` : ""}</span>
        </button>
        {menuOpen && (
          <>
            <div className="scrim" onMouseDown={() => setMenuOpen(false)} />
            <div className="popover foot-pop">
              <div className="row">
                <span className="lbl">{t.theme}</span>
                <div className="seg">
                  {(["system", "light", "dark"] as Theme[]).map((option) => (
                    <button key={option} className={theme === option ? "active" : ""} onClick={() => setTheme(option)}>
                      {option === "system" ? t.themeSystem : option === "light" ? t.themeLight : t.themeDark}
                    </button>
                  ))}
                </div>
              </div>
              <div className="menu">
                <button
                  className="menu-item"
                  onClick={() => {
                    setMenuOpen(false);
                    setSettingsOpen(true);
                  }}
                >
                  <span className="mi-icon">
                    <Icon.settings />
                  </span>
                  <span className="mi-body">
                    <span className="mi-title">{t.preferences}</span>
                  </span>
                  <span className="mi-icon">
                    <Icon.chevR />
                  </span>
                </button>
                <button
                  className="menu-item"
                  onClick={() => {
                    setMenuOpen(false);
                    openPanel("help");
                  }}
                >
                  <span className="mi-icon">
                    <Icon.list />
                  </span>
                  <span className="mi-body">
                    <span className="mi-title">{t.commands}</span>
                  </span>
                  <kbd>⌘/</kbd>
                </button>
                <button
                  className="menu-item"
                  onClick={() => {
                    setMenuOpen(false);
                    openPanel("shortcuts");
                  }}
                >
                  <span className="mi-icon">
                    <Icon.keyboard />
                  </span>
                  <span className="mi-body">
                    <span className="mi-title">{t.shortcuts}</span>
                  </span>
                </button>
              </div>
            </div>
          </>
        )}
      </div>
    </aside>
  );
}

export type { Accent };

import { useEffect } from "react";

import { ChatHeader } from "./components/ChatHeader";
import { Composer } from "./components/Composer";
import { PinnedPlan } from "./components/PinnedPlan";
import { SettingsModal } from "./components/SettingsModal";
import { Sidebar } from "./components/Sidebar";
import { Toasts } from "./components/Toasts";
import { Transcript } from "./components/Transcript";
import { Workbench } from "./components/Workbench";
import { Icon } from "./icons";
import { useT } from "./i18n";
import { selectTurnActive, useStore } from "./store";

export function App() {
  const t = useT();
  const hasToken = useStore((s) => s.hasToken);
  const sidebarOpen = useStore((s) => s.sidebarOpen);
  const sidebarCollapsed = useStore((s) => s.sidebarCollapsed);
  const workbenchOpen = useStore((s) => s.workbenchOpen);
  const settingsOpen = useStore((s) => s.settingsOpen);
  const sessionId = useStore((s) => s.sessionId);
  const hasItems = useStore((s) => s.items.length > 0);

  useEffect(() => {
    document.documentElement.lang = useStore.getState().language === "zh" ? "zh-CN" : "en";
  }, []);

  useEffect(() => {
    const onKey = (event: KeyboardEvent) => {
      const state = useStore.getState();
      const mod = event.ctrlKey || event.metaKey;
      if (event.key === "Escape") {
        if (state.settingsOpen) {
          state.setSettingsOpen(false);
          event.preventDefault();
        } else if (state.sidebarOpen) {
          state.toggleSidebar(false);
        } else if (selectTurnActive(state) && !(document.activeElement instanceof HTMLTextAreaElement && state.draft)) {
          state.cancelTurn();
        } else if (state.workbenchOpen && window.innerWidth <= 1180) {
          state.toggleWorkbench(false);
        }
        return;
      }
      if (mod && event.shiftKey && event.key.toLowerCase() === "o") {
        event.preventDefault();
        void state.newSession();
      } else if (mod && event.key === "/") {
        event.preventDefault();
        state.openPanel(state.workbenchOpen && state.panel === "help" ? null : "help");
      } else if (mod && event.key === ",") {
        event.preventDefault();
        state.setSettingsOpen(!state.settingsOpen);
      } else if (mod && event.key.toLowerCase() === "b") {
        event.preventDefault();
        if (window.innerWidth <= 820) state.toggleSidebar();
        else state.toggleSidebarCollapsed();
      } else if (mod && event.key.toLowerCase() === "k") {
        event.preventDefault();
        const composer = document.getElementById("composer-input") as HTMLTextAreaElement | null;
        if (composer) {
          composer.focus();
          if (!state.draft.startsWith("/")) state.setDraft("/" + state.draft);
        }
      }
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, []);

  if (!hasToken) {
    return (
      <div className="gate">
        <div className="gate-card">
          <div className="brand">
            <span className="mark">
              <Icon.spark />
            </span>
            <span>{t.brand}</span>
          </div>
          <h2>{t.noToken}</h2>
          <p className="muted">{t.noTokenBody}</p>
        </div>
      </div>
    );
  }

  const empty = !sessionId || !hasItems;

  return (
    <div className={`app${sidebarOpen ? " sidebar-open" : ""}`}>
      {!sidebarCollapsed && <Sidebar />}
      <div className="backdrop" onClick={() => useStore.getState().toggleSidebar(false)} />
      <main className="main">
        <div className="main-card">
          <div className="chat">
            <ChatHeader />
            <div className={`chat-body${empty ? " empty" : ""}`}>
              <Transcript />
              <div className="below">
                <div className="below-col">
                  <PinnedPlan />
                  <Composer />
                </div>
              </div>
            </div>
          </div>
          {workbenchOpen && <Workbench />}
          {settingsOpen && <SettingsModal />}
        </div>
      </main>
      <Toasts />
    </div>
  );
}

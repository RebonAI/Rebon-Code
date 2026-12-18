import { memo, useEffect, useLayoutEffect, useMemo, useRef, useState, type ReactNode } from "react";

import { Icon } from "../icons";
import { useT } from "../i18n";
import { selectTurnActive, useStore, type AssistantItem, type SystemItem, type TranscriptItem, type UserItem } from "../store";
import { Markdown } from "./Markdown";
import { PermissionCard } from "./PermissionCard";
import { ThoughtRow, ToolRow } from "./ToolRow";

const UserMessage = memo(function UserMessage({ item }: { item: UserItem }) {
  const t = useT();
  return (
    <div className="msg-row user">
      <div className={`bubble-user${item.queued ? " queued" : ""}`}>
        {item.queued && <span className="chip accent tag">{t.queuedTag}</span>}
        {item.images.length > 0 && (
          <div className="attachments">
            {item.images.map((image, index) => (
              <img key={index} src={`data:${image.mimeType};base64,${image.data}`} alt="" />
            ))}
          </div>
        )}
        {item.attachments.length > 0 && (
          <div className="attachments">
            {item.attachments.map((file, index) => (
              <span key={index} className="attach-chip">
                <Icon.file />
                {file.name}
              </span>
            ))}
          </div>
        )}
        {item.text}
      </div>
    </div>
  );
});

const AgentText = memo(function AgentText({ item }: { item: AssistantItem }) {
  return <div className={`agent-text${item.streaming ? " cursor" : ""}`}>{item.plain ? <pre className="report">{item.text}</pre> : <Markdown source={item.text} />}</div>;
});

const SystemLine = memo(function SystemLine({ item }: { item: SystemItem }) {
  return <div className={`sys-line ${item.level}`}>{item.markdown ? <Markdown source={item.text} className="compact" /> : item.text}</div>;
});

/** Consecutive tool and thinking items become one timeline block. */
function group(items: TranscriptItem[]): Array<{ key: string; kind: "timeline"; items: TranscriptItem[] } | { key: string; kind: "item"; item: TranscriptItem }> {
  const out: Array<{ key: string; kind: "timeline"; items: TranscriptItem[] } | { key: string; kind: "item"; item: TranscriptItem }> = [];
  let run: TranscriptItem[] = [];
  const flush = () => {
    if (run.length) {
      out.push({ key: `tl-${run[0].id}`, kind: "timeline", items: run });
      run = [];
    }
  };
  for (const item of items) {
    if (item.kind === "tool" || item.kind === "thinking") run.push(item);
    else {
      flush();
      out.push({ key: item.id, kind: "item", item });
    }
  }
  flush();
  return out;
}

function greeting(t: ReturnType<typeof useT>): string {
  const hour = new Date().getHours();
  if (hour < 5) return t.greetingNight;
  if (hour < 12) return t.greetingMorning;
  if (hour < 14) return t.greetingNoon;
  if (hour < 18) return t.greetingAfternoon;
  return t.greetingEvening;
}

export function Transcript() {
  const t = useT();
  const items = useStore((s) => s.items);
  const sessionId = useStore((s) => s.sessionId);
  const sessions = useStore((s) => s.sessions);
  const sessionLoading = useStore((s) => s.sessionLoading);
  const turnActive = useStore(selectTurnActive);
  const status = useStore((s) => s.status);
  const permissions = useStore((s) => s.permissions);
  const openSession = useStore((s) => s.openSession);
  const ref = useRef<HTMLDivElement>(null);
  const [stick, setStick] = useState(true);

  const blocks = useMemo(() => group(items), [items]);
  const mine = permissions.filter((p) => p.params.sessionId === sessionId);
  const elsewhere = permissions.filter((p) => p.params.sessionId !== sessionId);

  const onScroll = () => {
    const node = ref.current;
    if (!node) return;
    setStick(node.scrollHeight - node.scrollTop - node.clientHeight < 48);
  };

  useLayoutEffect(() => {
    const node = ref.current;
    if (node && stick) node.scrollTop = node.scrollHeight;
  }, [items, mine.length, stick]);

  useEffect(() => {
    setStick(true);
    const node = ref.current;
    if (node) node.scrollTop = node.scrollHeight;
  }, [sessionId]);

  const empty = !sessionId || (items.length === 0 && !sessionLoading);

  if (empty && mine.length === 0) {
    return (
      <div className="empty-state">
        <div className="greet">{greeting(t)}</div>
        <div className="ask">{t.greetingAsk}</div>
        <div className="hint">{t.emptyHint}</div>
        {elsewhere.length > 0 && <PendingElsewhere pending={elsewhere} sessions={sessions} openSession={openSession} />}
      </div>
    );
  }

  const last = items[items.length - 1];
  const showWorking = turnActive && (!last || last.kind !== "assistant" || !last.streaming);

  return (
    <div className="transcript-wrap">
      <div ref={ref} className="transcript" onScroll={onScroll} aria-live="polite">
        <div className="transcript-col">
          {elsewhere.length > 0 && <PendingElsewhere pending={elsewhere} sessions={sessions} openSession={openSession} />}
          {sessionLoading && items.length === 0 && <div className="sys-line">{t.loading}</div>}
          {blocks.map((block) =>
            block.kind === "timeline" ? (
              <div key={block.key} className="msg-row">
                <div className="timeline">{block.items.map((item) => (item.kind === "tool" ? <ToolRow key={item.id} item={item} /> : item.kind === "thinking" ? <ThoughtRow key={item.id} item={item} /> : null))}</div>
              </div>
            ) : (
              <Item key={block.key} item={block.item} />
            ),
          )}
          {mine.map((pending) => (
            <div key={String(pending.id)} className="msg-row">
              <PermissionCard pending={pending} />
            </div>
          ))}
          {showWorking && (
            <div className="working-line">
              <span className="spinner" />
              <span>{status || t.working}</span>
            </div>
          )}
        </div>
      </div>
      {!stick && (
        <button
          className="jump"
          onClick={() => {
            setStick(true);
            const node = ref.current;
            if (node) node.scrollTop = node.scrollHeight;
          }}
        >
          ↓ {t.jumpLatest}
        </button>
      )}
    </div>
  );
}

function Item({ item }: { item: TranscriptItem }): ReactNode {
  switch (item.kind) {
    case "user":
      return <UserMessage item={item} />;
    case "assistant":
      return (
        <div className="msg-row">
          <AgentText item={item} />
        </div>
      );
    case "system":
      return <SystemLine item={item} />;
    default:
      return null;
  }
}

function PendingElsewhere({
  pending,
  sessions,
  openSession,
}: {
  pending: ReturnType<typeof useStore.getState>["permissions"];
  sessions: ReturnType<typeof useStore.getState>["sessions"];
  openSession: (id: string) => Promise<void>;
}) {
  const t = useT();
  const first = pending[0];
  const session = sessions.find((s) => s.sessionId === first.params.sessionId);
  return (
    <div className="pending-banner">
      <Icon.alert />
      <span>
        {t.pendingElsewhere(pending.length)} · {session?.title ?? first.params.sessionId}
      </span>
      <span className="spacer" />
      <button className="btn sm" onClick={() => void openSession(first.params.sessionId)}>
        {t.openIt}
      </button>
    </div>
  );
}

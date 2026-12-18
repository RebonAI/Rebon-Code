import { memo, useMemo, useState } from "react";

import type { DiffContent, ToolCallContent } from "../acp/types";
import { lineDiff } from "../diff";
import { Icon } from "../icons";
import { useT, type Dict } from "../i18n";
import type { ThinkingItem, ToolItem } from "../store";

function pretty(value: unknown): string {
  if (typeof value === "string") return value;
  try {
    return JSON.stringify(value, null, 2);
  } catch {
    return String(value);
  }
}

type Word = { key: "read" | "edit" | "run" | "search" | "fetch" | "delete" | "move" | "think" | "other"; cls: string; label: (t: Dict) => string };

const WORDS: Record<string, Word> = {
  read: { key: "read", cls: "", label: (t) => t.toolRead },
  edit: { key: "edit", cls: "edit", label: (t) => t.toolEdit },
  execute: { key: "run", cls: "run", label: (t) => t.toolRun },
  search: { key: "search", cls: "", label: (t) => t.toolSearch },
  fetch: { key: "fetch", cls: "", label: (t) => t.toolFetch },
  delete: { key: "delete", cls: "", label: (t) => t.toolDelete },
  move: { key: "move", cls: "", label: (t) => t.toolMove },
  think: { key: "think", cls: "", label: (t) => t.toolThink },
  other: { key: "other", cls: "", label: (t) => t.toolOther },
};

/** The one-line label: the path, command or query the call is about. */
function labelOf(item: ToolItem): string {
  const input = item.rawInput as Record<string, unknown> | undefined;
  if (input && typeof input === "object") {
    for (const key of ["command", "file_path", "path", "pattern", "query", "url", "description", "prompt", "skill"]) {
      const value = input[key];
      if (typeof value === "string" && value.trim()) return value.split("\n")[0];
    }
  }
  return item.title;
}

/** `+n −m` for an edit, the location count for a search, nothing else. */
function metaOf(item: ToolItem): { text: string; cls: string } | null {
  const input = item.rawInput as Record<string, unknown> | undefined;
  if (input && typeof input.old_string === "string" && typeof input.new_string === "string") {
    const { lines } = lineDiff(input.old_string, input.new_string, 0);
    const add = lines.filter((l) => l.kind === "add").length;
    const del = lines.filter((l) => l.kind === "del").length;
    return { text: `+${add} −${del}`, cls: "add" };
  }
  if (input && typeof input.content === "string" && typeof input.file_path === "string") {
    return { text: `+${input.content.split("\n").length}`, cls: "add" };
  }
  const diff = item.content.find((c): c is DiffContent => c.type === "diff");
  if (diff) {
    const { lines } = lineDiff(diff.oldText ?? "", diff.newText, 0);
    return { text: `+${lines.filter((l) => l.kind === "add").length} −${lines.filter((l) => l.kind === "del").length}`, cls: "add" };
  }
  if (item.locations.length > 1) return { text: `${item.locations.length}`, cls: "" };
  return null;
}

export function DiffView({ path, oldText, newText }: { path?: string; oldText: string | null; newText: string }) {
  const { lines, truncated } = useMemo(() => lineDiff(oldText ?? "", newText), [oldText, newText]);
  return (
    <div className="diff">
      {path && <div className="diff-path">{path}</div>}
      {truncated && <div className="diff-path">…</div>}
      {lines.map((line, index) => (
        <div key={index} className={`diff-line ${line.text === "⋯" && line.kind === "context" ? "gap" : line.kind}`}>
          <span className="ln">{line.oldNo ?? ""}</span>
          <span className="ln">{line.newNo ?? ""}</span>
          <span className="txt">{(line.kind === "add" ? "+ " : line.kind === "del" ? "- " : "  ") + line.text}</span>
        </div>
      ))}
    </div>
  );
}

function InputView({ item, t }: { item: ToolItem; t: Dict }) {
  const input = item.rawInput as Record<string, unknown> | undefined;
  if (!input) return null;
  if (typeof input.old_string === "string" && typeof input.new_string === "string") {
    return <DiffView path={String(input.file_path ?? "")} oldText={input.old_string} newText={input.new_string} />;
  }
  if (typeof input.content === "string" && typeof input.file_path === "string" && Object.keys(input).length <= 2) {
    return <DiffView path={String(input.file_path)} oldText={null} newText={input.content} />;
  }
  if (typeof input.command === "string") {
    const rest = { ...input };
    delete rest.command;
    delete rest.description;
    return (
      <>
        <div className="d-label">{t.toolInput}</div>
        <pre className="cmd">{input.command}</pre>
        {Object.keys(rest).length > 0 && <pre>{pretty(rest)}</pre>}
      </>
    );
  }
  return (
    <>
      <div className="d-label">{t.toolInput}</div>
      <pre>{pretty(input)}</pre>
    </>
  );
}

function ContentView({ content }: { content: ToolCallContent[] }) {
  return (
    <>
      {content.map((item, index) => {
        if (item.type === "diff") return <DiffView key={index} path={item.path} oldText={item.oldText} newText={item.newText} />;
        if (item.type === "terminal") return <pre key={index}>[terminal {item.terminalId}]</pre>;
        const block = item.content;
        if (block.type === "text") return <pre key={index}>{block.text}</pre>;
        if (block.type === "image") return <img key={index} src={`data:${block.mimeType};base64,${block.data}`} alt="" />;
        if (block.type === "resource") return <pre key={index}>{block.resource.text ?? block.resource.uri}</pre>;
        if (block.type === "resource_link") return <pre key={index}>{block.uri}</pre>;
        return <pre key={index}>{pretty(block)}</pre>;
      })}
    </>
  );
}

export const ToolRow = memo(function ToolRow({ item }: { item: ToolItem }) {
  const t = useT();
  const [open, setOpen] = useState<boolean | null>(null);
  const failed = item.status === "failed";
  const expanded = open ?? failed;
  const word = WORDS[String(item.toolKind)] ?? WORDS.other;
  const running = item.status === "in_progress" || item.status === "pending";
  const meta = metaOf(item);
  const hasOutput = item.content.length > 0 || item.rawOutput !== undefined || item.resultText !== undefined;

  return (
    <div className="tl-item">
      <button className="tl-row" onClick={() => setOpen(!expanded)} aria-expanded={expanded} title={item.title}>
        <span className={`status${failed ? " fail" : running ? "" : " ok"}`}>{running ? <span className="spinner" /> : failed ? <Icon.x /> : <Icon.check />}</span>
        <span className={`word ${failed ? "fail" : word.cls}`}>{word.label(t)}</span>
        <span className="label">{labelOf(item)}</span>
        {item.autoAllowed && <span className="meta" title={t.autoAllowed}>auto</span>}
        {meta && <span className={`meta ${meta.cls}`}>{meta.text}</span>}
        <span className="caret">{expanded ? <Icon.chevD /> : <Icon.chevR />}</span>
      </button>
      {expanded && (
        <div className="tl-detail">
          <InputView item={item} t={t} />
          {item.locations.length > 0 && (
            <>
              <div className="d-label">{t.toolFiles}</div>
              <pre>{item.locations.map((l) => l.path + (l.line ? `:${l.line}` : "")).join("\n")}</pre>
            </>
          )}
          {hasOutput && (
            <>
              <div className="d-label">{item.resultIsError ? t.toolError : t.toolOutput}</div>
              {item.content.length > 0 ? (
                <ContentView content={item.content} />
              ) : item.resultText !== undefined ? (
                <pre className={item.resultIsError ? "error" : ""}>{item.resultText}</pre>
              ) : (
                <pre>{pretty(item.rawOutput)}</pre>
              )}
            </>
          )}
        </div>
      )}
    </div>
  );
});

export const ThoughtRow = memo(function ThoughtRow({ item }: { item: ThinkingItem }) {
  const t = useT();
  const [open, setOpen] = useState<boolean | null>(null);
  const expanded = open ?? !item.done;
  const first = item.text.trim().split("\n")[0] ?? "";
  return (
    <div className="tl-item">
      <button className="tl-row" onClick={() => setOpen(!expanded)} aria-expanded={expanded}>
        <span className="status">{item.done ? <span style={{ display: "flex", color: "var(--faint)" }}><Icon.brain /></span> : <span className="spinner" />}</span>
        <span className="word">{item.done ? t.thought : t.thinking}</span>
        <span className="label thought">{first}</span>
        <span className="caret">{expanded ? <Icon.chevD /> : <Icon.chevR />}</span>
      </button>
      {expanded && (
        <div className="tl-detail">
          <div className="thought-text">{item.text}</div>
        </div>
      )}
    </div>
  );
});

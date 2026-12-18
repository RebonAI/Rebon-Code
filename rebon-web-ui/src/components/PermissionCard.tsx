import { useState } from "react";

import type { AskUserQuestionInput, JsonValue, PermissionOption, RequestPermissionParams } from "../acp/types";
import { Icon } from "../icons";
import { useT } from "../i18n";
import { useStore, type PendingPermission } from "../store";
import { Markdown } from "./Markdown";
import { DiffView } from "./ToolRow";

function pretty(value: unknown): string {
  if (typeof value === "string") return value;
  try {
    return JSON.stringify(value, null, 2);
  } catch {
    return String(value);
  }
}

function isAskUserQuestion(params: RequestPermissionParams): params is RequestPermissionParams & { toolInput: AskUserQuestionInput } {
  const input = params.toolInput as AskUserQuestionInput | undefined;
  return params.toolName === "AskUserQuestion" && Array.isArray(input?.questions);
}

interface Answer {
  selected: number[];
  other: string;
}

function AskCard({ pending }: { pending: PendingPermission & { params: RequestPermissionParams & { toolInput: AskUserQuestionInput } } }) {
  const t = useT();
  const answerPermission = useStore((s) => s.answerPermission);
  const { id, params } = pending;
  const questions = params.toolInput.questions;
  const [answers, setAnswers] = useState<Answer[]>(() => questions.map(() => ({ selected: [], other: "" })));
  const [active, setActive] = useState(0);
  const allow = params.options.find((o) => o.kind === "allow_once") ?? params.options.find((o) => o.kind.startsWith("allow")) ?? params.options[0];
  const complete = answers.every((a) => a.selected.length > 0 || a.other.trim());

  const submit = () => {
    const answerMap: Record<string, string> = {};
    const annotations: Record<string, { preview?: string; notes?: string }> = {};
    questions.forEach((question, index) => {
      const answer = answers[index];
      const labels = answer.selected.map((i) => question.options[i]?.label).filter(Boolean) as string[];
      const other = answer.other.trim();
      let text: string;
      if (labels.length === 0) {
        if (!other) return;
        text = other;
      } else if (question.multiSelect) text = labels.join(", ");
      else text = labels[0];
      answerMap[question.question] = text;
      const annotation: { preview?: string; notes?: string } = {};
      if (!question.multiSelect && answer.selected.length) {
        const preview = question.options[answer.selected[0]]?.preview;
        if (preview) annotation.preview = preview;
      }
      if (labels.length && other) annotation.notes = other;
      if (Object.keys(annotation).length) annotations[question.question] = annotation;
    });
    const updatedInput: Record<string, JsonValue> = { ...(params.toolInput as Record<string, JsonValue>), answers: answerMap };
    if (Object.keys(annotations).length) updatedInput.annotations = annotations;
    answerPermission(id, { outcome: { outcome: "selected", optionId: allow?.optionId ?? "allow_once", updatedInput }, updatedInput });
  };

  const question = questions[active];
  const answer = answers[active];
  const preview = !question.multiSelect && answer.selected.length ? question.options[answer.selected[0]]?.preview : undefined;
  const chosen = answer.selected.length ? question.options[answer.selected[0]]?.label : answer.other.trim() || null;

  return (
    <div className="card">
      <div className="card-head divided">
        <span className="card-icon ask">
          <Icon.help />
        </span>
        <div className="card-titles">
          <span className="card-title">{question.header ?? t.questionTitle}</span>
          <span className="card-sub">{question.question}</span>
        </div>
      </div>
      {questions.length > 1 && (
        <div className="ask-tabs">
          {questions.map((q, index) => (
            <button key={index} className={`ask-tab${index === active ? " active" : ""}${answers[index].selected.length || answers[index].other.trim() ? " done" : ""}`} onClick={() => setActive(index)}>
              {q.header || `Q${index + 1}`}
            </button>
          ))}
        </div>
      )}
      <div className="card-body">
        {question.options.map((option, index) => {
          const on = answer.selected.includes(index);
          const recommended = /\(recommended\)|（推荐）|推荐/i.test(option.label);
          return (
            <button
              key={index}
              className={`opt-row${on ? " on" : ""}`}
              onClick={() => {
                const next = answers.slice();
                const current = next[active];
                next[active] = {
                  ...current,
                  selected: question.multiSelect ? (on ? current.selected.filter((i) => i !== index) : [...current.selected, index]) : [index],
                };
                setAnswers(next);
              }}
            >
              <span className={`radio${question.multiSelect ? " box" : ""}`}>{on && <i />}</span>
              <span className="ob">
                <span className="ot">
                  <span>{option.label.replace(/\s*\((recommended)\)\s*$/i, "")}</span>
                  {recommended && <span className="chip accent">{t.recommended}</span>}
                </span>
                {option.description && <span className="od">{option.description}</span>}
              </span>
            </button>
          );
        })}
        <div className="ask-other">
          <input
            type="text"
            placeholder={t.questionOtherPlaceholder}
            value={answer.other}
            onChange={(event) => {
              const next = answers.slice();
              next[active] = { ...next[active], other: event.target.value };
              setAnswers(next);
            }}
          />
        </div>
        <span className="ask-hint">{chosen ? t.questionChosen(chosen) : t.questionHint}</span>
      </div>
      {preview && (
        <div className="ask-preview">
          <Markdown source={"```\n" + preview + "\n```"} className="compact" />
        </div>
      )}
      <div className="card-actions">
        <button className="btn ghost" onClick={() => answerPermission(id, { outcome: { outcome: "cancelled" } })}>
          {t.cancel}
        </button>
        <span className="spacer" />
        {active < questions.length - 1 ? (
          <button className="btn primary" onClick={() => setActive(active + 1)} disabled={!(answer.selected.length || answer.other.trim())}>
            {t.next}
          </button>
        ) : (
          <button className="btn primary" onClick={submit} disabled={!complete}>
            {t.submit}
          </button>
        )}
      </div>
    </div>
  );
}

function optionKindOrder(option: PermissionOption): number {
  switch (option.kind) {
    case "reject_always":
      return 0;
    case "reject_once":
      return 1;
    case "allow_once":
      return 2;
    case "allow_always":
      return 3;
    default:
      return 4;
  }
}

function GenericCard({ pending }: { pending: PendingPermission }) {
  const t = useT();
  const answerPermission = useStore((s) => s.answerPermission);
  const { id, params } = pending;
  const [note, setNote] = useState("");
  const input = params.toolInput as Record<string, unknown> | undefined;
  const isExitPlan = params.toolName === "ExitPlanMode";
  const plan = isExitPlan && typeof input?.plan === "string" ? (input.plan as string) : null;
  const isEdit = Boolean(input && typeof input.old_string === "string" && typeof input.new_string === "string");
  const isWrite = Boolean(input && typeof input.content === "string" && typeof input.file_path === "string");
  const command = input && typeof input.command === "string" ? input.command : null;
  const filePath = input && typeof input.file_path === "string" ? input.file_path : null;
  const danger = /delete|remove|rm\b|drop/i.test(String(params.title ?? "") + " " + (command ?? ""));
  const options = params.options.slice().sort((a, b) => optionKindOrder(a) - optionKindOrder(b));
  const rejects = options.filter((o) => o.kind.startsWith("reject"));
  const allows = options.filter((o) => !o.kind.startsWith("reject"));
  const metadata = params.metadata as { kind?: string; audit?: Record<string, unknown> } | undefined;

  return (
    <div className={`card${danger ? " danger" : ""}`}>
      <div className="card-head">
        <span className={`card-icon${danger ? " danger" : ""}`}>{isExitPlan ? <Icon.list /> : command ? <Icon.terminal /> : isEdit || isWrite ? <Icon.code /> : <Icon.shield />}</span>
        <div className="card-titles">
          <span className="card-title">
            <span>{params.title ?? (params.toolName ? t.permissionTitle(params.toolName) : t.permissionGeneric)}</span>
            <span className={`chip${danger ? " err" : ""}`}>{isExitPlan ? t.planApproval : params.toolName ?? t.permission}</span>
          </span>
          {params.message && <span className="card-sub">{params.message}</span>}
        </div>
      </div>
      {plan ? (
        <div className="card-plan">
          <Markdown source={plan} />
        </div>
      ) : isEdit ? (
        <div className="card-diff">
          <DiffView path={filePath ?? undefined} oldText={String(input!.old_string)} newText={String(input!.new_string)} />
        </div>
      ) : isWrite ? (
        <div className="card-diff">
          <DiffView path={filePath ?? undefined} oldText={null} newText={String(input!.content)} />
        </div>
      ) : command ? (
        <div className="card-mono">
          <span className="glyph">$</span>
          <pre>{command}</pre>
        </div>
      ) : params.toolInput !== undefined && params.toolInput !== null ? (
        <div className="card-mono">
          <pre>{pretty(params.toolInput)}</pre>
        </div>
      ) : null}
      {metadata?.audit && (
        <div className="card-mono">
          <pre>{pretty(metadata.audit)}</pre>
        </div>
      )}
      <div className="card-scope">
        <span className="ic">
          <Icon.shield />
        </span>
        <span>{t.permissionScope}</span>
      </div>
      <div className="card-note">
        <input type="text" value={note} onChange={(event) => setNote(event.target.value)} placeholder={t.permissionNotePlaceholder} title={t.permissionNote} />
      </div>
      <div className="card-actions">
        {rejects.map((option) => (
          <button key={option.optionId} className="btn ghost" onClick={() => answerPermission(id, { outcome: { outcome: "selected", optionId: option.optionId, extraText: note.trim() || undefined } })}>
            {option.name}
          </button>
        ))}
        {rejects.length === 0 && (
          <button className="btn ghost" onClick={() => answerPermission(id, { outcome: { outcome: "cancelled" } })}>
            {t.cancel}
          </button>
        )}
        <span className="spacer" />
        {allows.map((option, index) => (
          <button
            key={option.optionId}
            className={`btn${index === allows.length - 1 ? (danger ? " danger" : " primary") : ""}`}
            onClick={() => answerPermission(id, { outcome: { outcome: "selected", optionId: option.optionId, extraText: note.trim() || undefined } })}
          >
            {option.name}
          </button>
        ))}
      </div>
    </div>
  );
}

/** One pending request, rendered inline in the transcript. */
export function PermissionCard({ pending }: { pending: PendingPermission }) {
  if (isAskUserQuestion(pending.params)) return <AskCard pending={pending as PendingPermission & { params: RequestPermissionParams & { toolInput: AskUserQuestionInput } }} />;
  return <GenericCard pending={pending} />;
}

import { useState } from "react";

import { Icon } from "../icons";
import { useT } from "../i18n";
import { useStore } from "../store";

export function PinnedPlan() {
  const t = useT();
  const plan = useStore((s) => s.plan);
  const [open, setOpen] = useState(true);
  if (!plan.length) return null;
  const done = plan.filter((e) => e.status === "completed").length;
  const active = plan.find((e) => e.status === "in_progress")?.content ?? (done >= plan.length ? t.planDone : plan.find((e) => e.status === "pending")?.content ?? "");
  return (
    <div className="pinned-plan">
      <button className="pp-head" onClick={() => setOpen(!open)}>
        <span className="pp-lbl">{t.plan}</span>
        <span className="pp-title">{active}</span>
        <span className="pp-prog">
          {done} / {plan.length}
        </span>
        <span className="caret" style={{ display: "flex", color: "var(--faint)", fontSize: 11 }}>
          {open ? <Icon.chevD /> : <Icon.chevR />}
        </span>
      </button>
      {open && (
        <div className="pp-steps">
          {plan.map((entry, index) => {
            const cls = entry.status === "completed" ? "done" : entry.status === "in_progress" ? "active" : "";
            return (
              <div key={index} className={`pp-step ${cls}`}>
                <span className={`pp-mark ${cls}`}>{entry.status === "completed" ? <Icon.check /> : entry.status === "in_progress" ? <i /> : null}</span>
                <span className="t">{entry.content}</span>
              </div>
            );
          })}
        </div>
      )}
    </div>
  );
}

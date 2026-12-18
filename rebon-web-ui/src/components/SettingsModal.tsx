import { useState } from "react";

import { Icon } from "../icons";
import { useT } from "../i18n";
import { useStore, type Accent, type Language, type Theme } from "../store";

const ACCENT_SWATCH: Record<Accent, string> = { azure: "#4675a4", teal: "#00808b", plum: "#7750b1" };

export function SettingsModal() {
  const t = useT();
  const sessionId = useStore((s) => s.sessionId);
  const configOptions = useStore((s) => s.configOptions);
  const setConfigOption = useStore((s) => s.setConfigOption);
  const theme = useStore((s) => s.theme);
  const accent = useStore((s) => s.accent);
  const language = useStore((s) => s.language);
  const setTheme = useStore((s) => s.setTheme);
  const setAccent = useStore((s) => s.setAccent);
  const setLanguage = useStore((s) => s.setLanguage);
  const setSettingsOpen = useStore((s) => s.setSettingsOpen);
  const [drafts, setDrafts] = useState<Record<string, string>>({});

  const groups = new Map<string, typeof configOptions>();
  for (const option of configOptions) {
    const key = option.category ?? "other";
    groups.set(key, [...(groups.get(key) ?? []), option]);
  }

  return (
    <div className="modal" onClick={() => setSettingsOpen(false)}>
      <div className="modal-card" onClick={(event) => event.stopPropagation()}>
        <div className="modal-head">
          <span className="mt">{t.settings}</span>
          <button className="ibtn" title={t.close} onClick={() => setSettingsOpen(false)}>
            <Icon.x />
          </button>
        </div>
        <div className="modal-body">
          <div className="grp">
            <span className="grp-lbl">{t.appearance}</span>
            <div className="seg">
              {(["system", "light", "dark"] as Theme[]).map((option) => (
                <button key={option} className={theme === option ? "active" : ""} onClick={() => setTheme(option)}>
                  {option === "system" ? t.themeSystem : option === "light" ? t.themeLight : t.themeDark}
                </button>
              ))}
            </div>
          </div>
          <div className="grp">
            <span className="grp-lbl">{t.accent}</span>
            <div className="swatches">
              {(["azure", "teal", "plum"] as Accent[]).map((option) => (
                <button
                  key={option}
                  className={`swatch${accent === option ? " on" : ""}`}
                  style={{ background: ACCENT_SWATCH[option] }}
                  title={option === "azure" ? t.accentAzure : option === "teal" ? t.accentTeal : t.accentPlum}
                  onClick={() => setAccent(option)}
                />
              ))}
            </div>
          </div>
          <div className="grp">
            <span className="grp-lbl">{t.language}</span>
            <div className="seg">
              {(["zh", "en"] as Language[]).map((option) => (
                <button key={option} className={language === option ? "active" : ""} onClick={() => setLanguage(option)}>
                  {option === "zh" ? "中文" : "English"}
                </button>
              ))}
            </div>
          </div>

          <div className="grp">
            <span className="grp-lbl">{t.sessionOptions}</span>
            {!sessionId && <span className="muted small">{t.openSessionFirst}</span>}
            {Array.from(groups.entries()).map(([category, options]) => (
              <div key={category}>
                <span className="grp-lbl" style={{ display: "block", margin: "6px 0 2px", opacity: 0.8 }}>
                  {category}
                </span>
                {options.map((option) => (
                  <div key={option.id} className="setting">
                    <div>
                      <div className="sn">{option.name}</div>
                      {option.description && <div className="sd">{option.description}</div>}
                    </div>
                    {option.type === "select" ? (
                      <select value={option.currentValue} disabled={!sessionId} onChange={(event) => void setConfigOption(option.id, event.target.value).catch(() => undefined)}>
                        {!option.options.some((o) => o.value === option.currentValue) && <option value={option.currentValue}>{option.currentValue}</option>}
                        {option.options.map((choice) => (
                          <option key={choice.value} value={choice.value} title={choice.description}>
                            {choice.name}
                          </option>
                        ))}
                      </select>
                    ) : (
                      <div className="row">
                        <input
                          type="text"
                          className="mono"
                          disabled={!sessionId}
                          value={drafts[option.id] ?? option.currentValue}
                          onChange={(event) => setDrafts({ ...drafts, [option.id]: event.target.value })}
                          onKeyDown={(event) => {
                            if (event.key === "Enter") {
                              const value = (drafts[option.id] ?? option.currentValue).trim();
                              if (value && value !== option.currentValue) void setConfigOption(option.id, value).catch(() => undefined);
                            }
                          }}
                        />
                        {drafts[option.id] !== undefined && drafts[option.id] !== option.currentValue && (
                          <button className="btn sm primary" onClick={() => void setConfigOption(option.id, drafts[option.id].trim()).catch(() => undefined)}>
                            {t.apply}
                          </button>
                        )}
                      </div>
                    )}
                  </div>
                ))}
              </div>
            ))}
          </div>
        </div>
      </div>
    </div>
  );
}

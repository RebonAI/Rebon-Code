/* UI copy in the two languages the desktop app ships (en, zh-CN). The
 * language follows the browser unless the user picks one in Settings.
 *
 * The strings themselves live in `i18n/` at the repository root, alongside the
 * desktop app's and the mobile app's — one source, three catalogues, so a
 * message that all three show is written once. `./i18n.generated` comes out of
 * that source by way of `cargo run -p rebon-i18n-gen`, and a Rust test fails
 * while the checked-in file disagrees with it.
 *
 * One entry stays here, below: `pendingElsewhere` picks its English plural
 * with a TypeScript expression rather than a placeholder, so it is code, not
 * data, and a shared source in JSON has nowhere to put it. */

import { en as generatedEn, zh as generatedZh } from "./i18n.generated";
import { useStore } from "./store";

export type Language = "en" | "zh";

const zh = {
  ...generatedZh,
  pendingElsewhere: (n: number) => `另有 ${n} 个待处理的请求来自其他会话`,
};

const en: { [K in keyof typeof zh]: (typeof zh)[K] } = {
  ...generatedEn,
  pendingElsewhere: (n: number) => `${n} more request${n > 1 ? "s" : ""} waiting in other sessions`,
};

export type Dict = typeof zh;

const dicts: Record<Language, Dict> = { zh, en };

export function detectLanguage(): Language {
  const tag = (navigator.language || "").toLowerCase();
  return tag.startsWith("zh") ? "zh" : "en";
}

export function dict(language: Language): Dict {
  return dicts[language] ?? en;
}

/** The current dictionary, re-rendering when the language changes. */
export function useT(): Dict {
  const language = useStore((s) => s.language);
  return dict(language);
}

/** The dictionary outside React (store actions, command handlers). */
export function tt(): Dict {
  return dict(useStore.getState().language);
}

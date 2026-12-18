/* Markdown → sanitized HTML with code highlighting. `marked` does the
 * parsing, DOMPurify the sanitizing (the model's text is untrusted), and a
 * small highlight.js core with the languages a coding agent actually
 * emits. */

import DOMPurify from "dompurify";
import hljs from "highlight.js/lib/core";
import bash from "highlight.js/lib/languages/bash";
import c from "highlight.js/lib/languages/c";
import cpp from "highlight.js/lib/languages/cpp";
import csharp from "highlight.js/lib/languages/csharp";
import css from "highlight.js/lib/languages/css";
import dart from "highlight.js/lib/languages/dart";
import diff from "highlight.js/lib/languages/diff";
import go from "highlight.js/lib/languages/go";
import ini from "highlight.js/lib/languages/ini";
import java from "highlight.js/lib/languages/java";
import javascript from "highlight.js/lib/languages/javascript";
import json from "highlight.js/lib/languages/json";
import kotlin from "highlight.js/lib/languages/kotlin";
import markdown from "highlight.js/lib/languages/markdown";
import plaintext from "highlight.js/lib/languages/plaintext";
import powershell from "highlight.js/lib/languages/powershell";
import python from "highlight.js/lib/languages/python";
import rust from "highlight.js/lib/languages/rust";
import shell from "highlight.js/lib/languages/shell";
import sql from "highlight.js/lib/languages/sql";
import swift from "highlight.js/lib/languages/swift";
import typescript from "highlight.js/lib/languages/typescript";
import xml from "highlight.js/lib/languages/xml";
import yaml from "highlight.js/lib/languages/yaml";
import { marked, type Tokens } from "marked";

const languages: Record<string, unknown> = {
  bash,
  sh: bash,
  zsh: bash,
  shell,
  console: shell,
  c,
  cpp,
  "c++": cpp,
  csharp,
  cs: csharp,
  css,
  dart,
  diff,
  patch: diff,
  go,
  golang: go,
  ini,
  toml: ini,
  java,
  javascript,
  js: javascript,
  jsx: javascript,
  mjs: javascript,
  json,
  jsonc: json,
  kotlin,
  kt: kotlin,
  markdown,
  md: markdown,
  plaintext,
  text: plaintext,
  txt: plaintext,
  powershell,
  ps1: powershell,
  pwsh: powershell,
  python,
  py: python,
  rust,
  rs: rust,
  sql,
  swift,
  typescript,
  ts: typescript,
  tsx: typescript,
  xml,
  html: xml,
  svg: xml,
  yaml,
  yml: yaml,
};

for (const [name, language] of Object.entries(languages)) {
  // highlight.js wants the registration function; aliases re-register it.
  hljs.registerLanguage(name, language as Parameters<typeof hljs.registerLanguage>[1]);
}

export function escapeHtml(text: string): string {
  return text.replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;").replace(/"/g, "&quot;");
}

export function highlight(code: string, language?: string): string {
  const lang = (language ?? "").trim().toLowerCase();
  if (lang && hljs.getLanguage(lang)) {
    try {
      return hljs.highlight(code, { language: lang, ignoreIllegals: true }).value;
    } catch {
      /* fall through */
    }
  }
  return escapeHtml(code);
}

const renderer = new marked.Renderer();
renderer.code = ({ text, lang }: Tokens.Code): string => {
  const language = (lang ?? "").split(/\s+/)[0];
  const body = highlight(text, language);
  const label = language ? `<span class="code-lang">${escapeHtml(language)}</span>` : "";
  return `<div class="code-block">${label}<button class="code-copy" type="button" data-copy title="Copy">Copy</button><pre><code class="hljs${language ? ` language-${escapeHtml(language)}` : ""}">${body}</code></pre></div>`;
};
renderer.link = ({ href, title, text }: Tokens.Link): string => {
  const safeHref = escapeHtml(href);
  const safeTitle = title ? ` title="${escapeHtml(title)}"` : "";
  return `<a href="${safeHref}"${safeTitle} target="_blank" rel="noopener noreferrer">${text}</a>`;
};

marked.setOptions({ renderer, gfm: true, breaks: false });

DOMPurify.addHook("afterSanitizeAttributes", (node) => {
  if (node.tagName === "A") {
    node.setAttribute("target", "_blank");
    node.setAttribute("rel", "noopener noreferrer");
  }
});

const purifyConfig = {
  USE_PROFILES: { html: true },
  ADD_ATTR: ["target", "data-copy"],
  FORBID_TAGS: ["style", "form", "input", "textarea", "select"],
};

export function renderMarkdown(source: string): string {
  let html: string;
  try {
    html = marked.parse(source, { async: false }) as string;
  } catch {
    html = `<p>${escapeHtml(source)}</p>`;
  }
  return DOMPurify.sanitize(html, purifyConfig);
}

/** Render a string that may be a fenced block or plain text, e.g. a tool's output. */
export function renderPlain(text: string): string {
  return escapeHtml(text);
}

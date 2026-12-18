import { memo, useEffect, useMemo, useRef } from "react";

import { renderMarkdown } from "../markdown";

/** Rendered markdown; copy buttons on code blocks are wired here. */
export const Markdown = memo(function Markdown({ source, className }: { source: string; className?: string }) {
  const html = useMemo(() => renderMarkdown(source), [source]);
  const ref = useRef<HTMLDivElement>(null);

  useEffect(() => {
    const root = ref.current;
    if (!root) return;
    const onClick = (event: Event) => {
      const target = event.target as HTMLElement;
      const button = target.closest("button[data-copy]") as HTMLButtonElement | null;
      if (!button || !root.contains(button)) return;
      const code = button.parentElement?.querySelector("pre code");
      if (!code) return;
      navigator.clipboard
        .writeText(code.textContent ?? "")
        .then(() => {
          button.textContent = "Copied";
          window.setTimeout(() => (button.textContent = "Copy"), 1500);
        })
        .catch(() => (button.textContent = "Failed"));
    };
    root.addEventListener("click", onClick);
    return () => root.removeEventListener("click", onClick);
  }, []);

  return <div ref={ref} className={`md${className ? ` ${className}` : ""}`} dangerouslySetInnerHTML={{ __html: html }} />;
});

/* A line diff for tool cards: old text vs new text → hunks of context,
 * removed and added lines. Myers would be nicer; an LCS table is enough
 * for the file sizes an edit tool reports, and past a size cap we show the
 * new text alone rather than stall the page. */

export type DiffLine = { kind: "context" | "add" | "del"; text: string; oldNo?: number; newNo?: number };

const MAX_LINES = 3000;

export function lineDiff(oldText: string, newText: string, context = 3): { lines: DiffLine[]; truncated: boolean } {
  // A trailing newline is a file ending properly, not an empty last line.
  const a = oldText === "" ? [] : oldText.replace(/\n$/, "").split("\n");
  const b = newText === "" ? [] : newText.replace(/\n$/, "").split("\n");
  if (a.length * b.length > MAX_LINES * MAX_LINES || a.length + b.length > MAX_LINES * 4) {
    return { lines: b.map((text, i) => ({ kind: "add", text, newNo: i + 1 })), truncated: true };
  }
  // LCS lengths, one row at a time would be enough for lengths, but we
  // need the path — keep the (n+1)*(m+1) table; sizes are capped above.
  const n = a.length;
  const m = b.length;
  const table: Uint32Array[] = new Array(n + 1);
  for (let i = 0; i <= n; i++) table[i] = new Uint32Array(m + 1);
  for (let i = n - 1; i >= 0; i--) {
    const row = table[i];
    const next = table[i + 1];
    for (let j = m - 1; j >= 0; j--) {
      row[j] = a[i] === b[j] ? next[j + 1] + 1 : Math.max(next[j], row[j + 1]);
    }
  }
  const all: DiffLine[] = [];
  let i = 0;
  let j = 0;
  while (i < n && j < m) {
    if (a[i] === b[j]) {
      all.push({ kind: "context", text: a[i], oldNo: i + 1, newNo: j + 1 });
      i++;
      j++;
    } else if (table[i + 1][j] >= table[i][j + 1]) {
      all.push({ kind: "del", text: a[i], oldNo: i + 1 });
      i++;
    } else {
      all.push({ kind: "add", text: b[j], newNo: j + 1 });
      j++;
    }
  }
  while (i < n) {
    all.push({ kind: "del", text: a[i], oldNo: i + 1 });
    i++;
  }
  while (j < m) {
    all.push({ kind: "add", text: b[j], newNo: j + 1 });
    j++;
  }
  // Trim context to a window around changes, marking gaps.
  const keep = new Array<boolean>(all.length).fill(false);
  for (let k = 0; k < all.length; k++) {
    if (all[k].kind === "context") continue;
    for (let c = Math.max(0, k - context); c <= Math.min(all.length - 1, k + context); c++) keep[c] = true;
  }
  const lines: DiffLine[] = [];
  let gap = false;
  for (let k = 0; k < all.length; k++) {
    if (keep[k]) {
      if (gap) lines.push({ kind: "context", text: "⋯" });
      gap = false;
      lines.push(all[k]);
    } else {
      gap = true;
    }
  }
  return { lines, truncated: false };
}

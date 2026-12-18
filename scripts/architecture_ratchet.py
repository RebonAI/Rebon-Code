#!/usr/bin/env python3
"""Architecture ratchet for Rebon-Code (`crates/`).

Each counter carries a budget that only ever goes down. Raising a budget needs
a `ratchet-raise: <reason>` line in a commit message (verified by
`--check-monotone REF`).

Counters:
- `tool_name_lists`: production files outside `crates/rebon-tool` that spell
  out `"NotebookEdit"`. Target: 1.
- `task_status_definitions`: `enum TaskStatus` definitions under `crates/`.
  Target: 1.
- `long_functions`: functions with 300 or more production lines under
  `crates/`. Target: 0.
- `silent_poison_locks`: `if let Ok(..) = ..lock()` / `.ok()` / `.unwrap_or*`
  without `into_inner` in production code under `crates/`. Target: 0.
- `cli_internal_use_sites`: `rebon_*::` paths written in `rebon-cli`'s own
  production code.

Usage:
    python3 scripts/architecture_ratchet.py                  # check, exit 1 if over
    python3 scripts/architecture_ratchet.py --update         # lower budgets that shrank
    python3 scripts/architecture_ratchet.py --report         # print, never fail
    python3 scripts/architecture_ratchet.py --list <counter> # print every hit
    python3 scripts/architecture_ratchet.py --check-monotone <REF>
"""

from __future__ import annotations

import argparse
import io
import json
import os
import re
import subprocess
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(HERE)
BUDGET_FILE = os.path.join(HERE, "architecture-budget.json")
BUDGET_REL = os.path.relpath(BUDGET_FILE, ROOT).replace("\\", "/")

SKIP_DIRS = ("target", "node_modules", ".rebon", ".git")


def is_test_path(rel: str) -> bool:
    parts = rel.replace("\\", "/").split("/")
    if "tests" in parts or "benches" in parts:
        return True
    name = parts[-1]
    return name.endswith("_test.rs") or name.endswith("_tests.rs")


def production_source(path: str) -> list[str]:
    try:
        lines = io.open(path, encoding="utf-8", errors="replace").read().split("\n")
    except OSError:
        return []

    kept: list[str] = []
    i = 0
    while i < len(lines):
        line = lines[i]
        stripped = line.lstrip()
        if stripped.startswith("#[cfg(test)]"):
            indent = len(line) - len(stripped)
            closer = " " * indent + "}"
            j = i + 1
            saw_open = False
            while j < len(lines):
                body = lines[j].rstrip()
                if body.endswith("{"):
                    saw_open = True
                if saw_open and lines[j] == closer:
                    break
                if not saw_open and (body.endswith(";") or (indent > 0 and body.endswith(","))):
                    break
                j += 1
            i = j + 1
            continue
        kept.append(line)
        i += 1
    return kept


def rust_files(scope: str, skip_tests: bool = True):
    base = os.path.join(ROOT, scope)
    if not os.path.isdir(base):
        return
    for dirpath, dirnames, filenames in os.walk(base):
        dirnames[:] = [d for d in dirnames if d not in SKIP_DIRS]
        for name in filenames:
            if not name.endswith(".rs"):
                continue
            full = os.path.join(dirpath, name)
            rel = os.path.relpath(full, ROOT).replace("\\", "/")
            if skip_tests and is_test_path(rel):
                continue
            yield full, rel


# ---------------------------------------------------------------- counters

FN_RE = re.compile(
    r"^(\s*)(?:pub(?:\([^)]*\))?\s+)?(?:const\s+|async\s+|unsafe\s+|extern\s+\"C\"\s+)*fn\s+[A-Za-z_][A-Za-z0-9_]*"
)
_LOCK_CALL = r"\.(?:lock|read|write)\(\)"
POISON_RE = re.compile(
    r"if let Ok\((?:mut )?[A-Za-z_][A-Za-z0-9_]*\)\s*=\s*.*" + _LOCK_CALL
    + r"|" + _LOCK_CALL + r"\s*\.ok\(\)"
    + r"|" + _LOCK_CALL + r"(?!.*into_inner).*\.unwrap_or(?:_else|_default)?\("
)
LONG_FN = 300
CRATE_PATH_RE = re.compile(r"\b(rebon_[a-z0-9_]+)::")


def count_tool_name_lists() -> tuple[int, list[str]]:
    hits = []
    for full, rel in rust_files("crates"):
        if rel.startswith("crates/rebon-tool/"):
            continue
        if any('"NotebookEdit"' in line for line in production_source(full)):
            hits.append(rel)
    return len(hits), hits


def count_task_status_definitions() -> tuple[int, list[str]]:
    hits = []
    for full, rel in rust_files("crates"):
        for line in production_source(full):
            if re.search(r"\benum TaskStatus\b", line):
                hits.append(rel)
                break
    return len(hits), hits


def long_functions_in(lines: list[str]) -> list[tuple[str, int]]:
    found = []
    i = 0
    while i < len(lines):
        m = FN_RE.match(lines[i])
        if not m:
            i += 1
            continue
        indent = m.group(1)
        name = lines[i].strip().split("fn ", 1)[1].split("(", 1)[0].split("<", 1)[0]
        closer = indent + "}"
        j = i
        saw_open = False
        while j < len(lines):
            body = lines[j].rstrip()
            if body.endswith("{"):
                saw_open = True
                break
            if body.endswith(";"):
                break
            j += 1
        if not saw_open:
            i = j + 1
            continue
        k = j + 1
        while k < len(lines) and lines[k] != closer:
            k += 1
        length = k - i + 1
        if length >= LONG_FN:
            found.append((name, length))
        i = k + 1
    return found


def count_long_functions() -> tuple[int, list[str]]:
    hits = []
    for full, rel in rust_files("crates"):
        for name, length in long_functions_in(production_source(full)):
            hits.append(f"{rel}::{name} ({length})")
    return len(hits), hits


def count_silent_poison_locks() -> tuple[int, list[str]]:
    hits = []
    for full, rel in rust_files("crates"):
        for n, line in enumerate(production_source(full), 1):
            if POISON_RE.search(line):
                hits.append(f"{rel}:{n}")
    return len(hits), hits


def count_cli_internal_use_sites() -> tuple[int, list[str]]:
    hits = []
    for full, rel in rust_files("crates/rebon-cli"):
        for n, line in enumerate(production_source(full), 1):
            if line.lstrip().startswith("//"):
                continue
            for name in CRATE_PATH_RE.findall(line):
                if name == "rebon_cli":
                    continue
                hits.append(f"{rel}:{n}  {name}")
    return len(hits), hits


COUNTERS = {
    "tool_name_lists": count_tool_name_lists,
    "task_status_definitions": count_task_status_definitions,
    "long_functions": count_long_functions,
    "silent_poison_locks": count_silent_poison_locks,
    "cli_internal_use_sites": count_cli_internal_use_sites,
}


# ---------------------------------------------------------------- budgets

def load_budgets() -> dict:
    with io.open(BUDGET_FILE, encoding="utf-8") as handle:
        return json.load(handle)


def save_budgets(data: dict) -> None:
    with io.open(BUDGET_FILE, "w", encoding="utf-8") as handle:
        json.dump(data, handle, indent=2, ensure_ascii=False)
        handle.write("\n")


def budgets_at(ref: str) -> dict | None:
    try:
        out = subprocess.run(
            ["git", "show", f"{ref}:{BUDGET_REL}"],
            cwd=ROOT, check=True, capture_output=True, text=True, encoding="utf-8",
        ).stdout
    except (subprocess.CalledProcessError, OSError):
        return None
    return json.loads(out)


def raise_justified_since(ref: str) -> bool:
    try:
        body = subprocess.run(
            ["git", "log", f"{ref}..HEAD", "--format=%B"],
            cwd=ROOT, check=True, capture_output=True, text=True, encoding="utf-8",
        ).stdout
    except (subprocess.CalledProcessError, OSError):
        return False
    return any(line.strip().lower().startswith("ratchet-raise:") for line in body.splitlines())


def raised_between(then: dict, now: dict) -> list[tuple[str, int, int]]:
    raised = []
    for key, budget in now.get("counters", {}).items():
        old = then.get("counters", {}).get(key)
        if old is not None and budget > old:
            raised.append((f"counters/{key}", old, budget))
    return raised


def main() -> int:
    parser = argparse.ArgumentParser(
        description=__doc__,
        formatter_class=argparse.RawDescriptionHelpFormatter,
    )
    parser.add_argument("--update", action="store_true",
                        help="lower any budget whose scope shrank")
    parser.add_argument("--report", action="store_true",
                        help="print the table and always exit 0")
    parser.add_argument("--check-monotone", metavar="REF",
                        help="fail if any budget is higher than at git REF")
    parser.add_argument("--allow-raise", action="store_true",
                        help="with --check-monotone: accept a raised budget (say why in the commit)")
    parser.add_argument("--list", metavar="COUNTER",
                        help="print every hit behind one counter and exit")
    args = parser.parse_args()

    if args.list:
        if args.list not in COUNTERS:
            print(f"unknown counter {args.list!r}; choose from {', '.join(COUNTERS)}")
            return 2
        count, hits = COUNTERS[args.list]()
        for hit in hits:
            print(hit)
        print(f"\n{args.list}: {count}")
        return 0

    data = load_budgets()
    counters = data.setdefault("counters", {})

    rows = []
    over = []
    shrank = []
    for name, fn in COUNTERS.items():
        actual, _hits = fn()
        budget = counters.get(name)
        if budget is None:
            counters[name] = actual
            budget = actual
        delta = actual - budget
        rows.append((name, actual, budget, delta, "count"))
        if delta > 0:
            over.append((name, actual, budget, delta))
        elif delta < 0:
            shrank.append(("counters", name, actual, delta))

    width = max(len(scope) for scope, *_ in rows)
    print(f"{'scope / counter'.ljust(width)}  {'now':>9}  {'budget':>9}  {'delta':>8}  unit")
    print("-" * (width + 42))
    for scope, actual, budget, delta, unit in rows:
        mark = "OVER" if delta > 0 else ("↓" if delta < 0 else "")
        print(f"{scope.ljust(width)}  {actual:>9,}  {budget:>9,}  "
              f"{delta:>+8,}  {unit}  {mark}")

    if args.update:
        if not shrank:
            print("\nNothing to lower — nothing came in under its budget.")
            save_budgets(data)
            return 0
        for section, key, actual, delta in shrank:
            data[section][key] = actual
            print(f"\nlowered {key} by {-delta:,} to {actual:,}")
        save_budgets(data)
        return 0

    if args.report:
        return 0

    failed = False
    if args.check_monotone:
        then = budgets_at(args.check_monotone)
        if then is None:
            print(
                f"\nFAIL  cannot read {BUDGET_REL} at {args.check_monotone}, so\n"
                "nothing was compared.\n"
            )
            return 2
        raised = raised_between(then, data)
        if raised:
            justified = args.allow_raise or raise_justified_since(args.check_monotone)
            print()
            for key, old, new in raised:
                print(f"{'RAISED' if justified else 'FAIL'}  {key} budget went "
                      f"{old:,} -> {new:,} since {args.check_monotone}")
            if not justified:
                print(
                    "\nBudgets only go down. Put a `ratchet-raise: <reason>` line\n"
                    "in the commit message (or pass --allow-raise locally).\n"
                )
                failed = True

    if over:
        print()
        for scope, actual, budget, delta in over:
            print(f"FAIL  {scope} is {delta:,} over its budget ({actual:,} > {budget:,})")
        print(
            "\n  - `--list <counter>` prints every hit behind a counter.\n"
            "  - If a raise is unavoidable, update scripts/architecture-budget.json\n"
            "    and include `ratchet-raise: <reason>` in the commit message.\n"
        )
        failed = True

    if failed:
        return 1
    if shrank:
        print("\nUnder budget. Run with --update to lock the gain in.")
    return 0


if __name__ == "__main__":
    sys.exit(main())

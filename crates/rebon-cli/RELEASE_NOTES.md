# Rebon CLI release notes

The startup banner shows the section for the running version once, the
first time that version starts. A version without a section shows nothing,
and `scripts/release-cli.sh` refuses to cut a release without one.

Each section is a `## <version>` heading followed by one to four `- ` items.
Keep every item within 36 columns: that is the narrowest the banner's notes
column gets, and a longer line is cut off.

## 1.41.0

- ACP session checkpoints & fork
- Unified memory vault & adapters
- Group compaction & daily memory
- Retire legacy /ceo orchestration

## 1.40.0

- Deep Antigravity ACP (agy) support
- ACP model, thought & perm controls
- Group handoff docs (GROUP.md)
- Auto-archive replies & group dirs

## 1.39.0

- Opt-in verify on router workers
- Remove legacy router group layer
- Clearer SaveMemory & ReadMemory
- Expand $ENV vars in API keys

## 1.38.1

- Leaner CLI: -43% size, -284 deps
- Plugins use sibling rebon-verve
- Gate math, outline & heavy tools
- Fix status line & CI test races

## 1.38.0

- Leaner CLI: -43% size, -284 deps
- Plugins use sibling rebon-verve
- Gate math, outline & heavy tools
- Fix status line pipe race on exit

## 1.37.2

- Cordis & DSH moved to dsh feature
- Leaner builds & marketplace pkgs
- Keep plugin-host & mods-runtime

## 1.37.1

- Cordis & DSH moved to dsh feature
- Leaner builds & marketplace pkgs
- Keep plugin-host & mods-runtime

## 1.37.0

- Append-only history for cache hits
- Auto-compact below 272k cost tier
- Truncate big outputs to temp logs
- Lean classifier & folded tool UI

## 1.36.1

- Minimal reuses tools across turns
- Keep tool order on session resume

## 1.36.0

- F6 opens agent terminal tabs
- Answer CLI prompts from Desktop
- Clearer tabs and smoother redraws
- Fix UTF-8, wide text and folding

## 1.35.0

- JS unified on Verve / Boa 0.22
- Router tasks: approval & dispatch
- Unified ACP runtime & MCP client
- Retired Agent Queue & Boa 0.19

## 1.34.0

- npx/node MCP, hooks run on Verve
- ACP agents need no Node.js
- Verve 0.2, with Node-compat fixes
- REBON_VERVE_SHIMS=off opts out

## 1.33.0

- @gemini: group members on ACP
- ACP permissions follow your mode
- Members on ACP answer with a turn
- Plan mode stops fs tool writes

## 1.32.0

- Steps go to group members: @Ada
- @codex, @claudecode start members
- Replies lead with their outcome
- Workflow steps run in --bg jobs

## 1.31.0

- Memory saved unasked, right folder
- Workers share project memory
- Router remembers across restarts
- Memory work folds to one line

## 1.30.0

- Claude chats are cached by default
- Memory kept without being asked
- Preferences stay in the index
- Groups brief a member once

## 1.29.0

- rebon agent installs ACP agents
- Groups work without MCP too
- Jobs run on the ACP agent named

## 1.28.1

- Bash output sent as plain text
- Cut-off reasoning is re-asked
- Thinking off is sent explicitly

## 1.28.0

- Leaner prompt, fewer requests
- Shell-first file tools by default
- Read deny rules cover shell reads
- Slow commands move to background

## 1.27.7

- Router talks to you via TellPerson
- Router reports progress on its own
- Quiet work gets a progress check

## 1.27.6

- Group messages show as notices
- Quoted task notices stay as text
- Mid-turn task notices show live

## 1.27.5

- Router grants reach scoped workers
- Revoked grants stop tool approvals
- Declined grants stay declined
- Router replies avoid stale rules

## 1.27.4

- Auto workers keep router permissions
- Questions return to the router
- Router ownership stays in sync

## 1.27.3

- Workers take their follow-up tasks
- Stale sessions compact on resume
- Idle compaction starts at 20k

## 1.27.2

- ReadMemory accepts user and index
- Router keeps provider on wake
- Follow-ups survive restarts
- Mid-turn replies stay visible

## 1.27.1

- Router reads project memory first
- It updates notes, not repeats them

## 1.27.0

- SaveMemory is always on hand
- Router keeps lessons per project
- Workers read their project's memory

## 1.26.0

- rebon router plans and runs tasks
- Watchdog catches stuck workers
- Events from any source by thread
- Sessions schedule their own wakeups

## 1.25.2

- Message other sessions with @handle
- Shell calls fold into read/search
- Queued messages show the edit key
- No Worked row while a question waits

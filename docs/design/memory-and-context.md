# Memory and context: design (2026-11-27)

Goal, as asked: memory that captures things on its own and often (user
preferences above all), context management that loses little prompt cache,
and — on the Rebon side — a group memory library and router memory that work
without agents having to remember to remember.

Built in three phases. Each ships on its own and is measured: cache hits from
`REBON_CACHE_TRACE=1` / `/cost` / the status line before and after, memory by
what lands in the stores.

## What is there today (surveyed 2026-11-27)

- **Instruction files** (REBON.md, `.rebon/rules`) load every session; rules
  with `paths:` never load (globs stored, never read).
- **Auto-memory** (`plugins/memory`): user scope `~/.rebon/memory/user/`, repo
  scope `~/.rebon/projects/<slug>/memory/`. Written only when the model calls
  `SaveMemory`. Only the two `MEMORY.md` indexes reach the prompt (200 lines /
  25 KB, then ~1,200 tokens), frozen in the stable `messages[0]` runtime block;
  mid-session edits are appended once as a `nested_memory` message.
- **Not wired:** per-turn recall (`memory/recall.rs`, a side-query picking up
  to 5 memories, documented as working), `surfacing.rs`, dream consolidation
  (`register_dream_task`, tests only).
- **Agent memory** (`memory:` frontmatter): legacy prompt, no budget, writes not
  auto-allowed.
- **Group memory** (`rebon-group`): facts only through `group_remember`;
  `group_recall` is a substring filter; for a Rebon member the inbox poller
  treats every turn as fresh and re-sends the briefing and the whole memory
  each turn (contradicting RFC-0009 §10 and `rebon-group` lib docs). The user
  cannot add a fact.
- **Router**: no group tools, not a group member. Workers start with the
  router's brief plus their project's instructions and memory; repo memory is
  the only knowledge that passes worker to worker, and only when the router
  saves it. A router restart starts a new conversation.
- **Caching**: Anthropic `cache_control` is off unless
  `REBON_ANTHROPIC_PROMPT_CACHE` is set (nothing sets it), and even then marks
  only tools and system. OpenAI-compatible providers get a stable
  `prompt_cache_key`. The prefix is otherwise built to stay byte-stable (frozen
  system, frozen `messages[0]`, transient context and attachments appended).
  Breakers: the date at local midnight (re-renders `messages[0]`), tool-set
  changes, mid-history pruning on providers without byte-exact caching,
  Anthropic server-side `clear_tool_uses` at 50k (re-prefills every sweep).
- **Compaction**: the prefix-aligned summary (same prefix, main model) is
  preferred where the prefix must stay; `/compact`, idle and replay compaction
  use the small model. Nothing is saved to memory before history is
  summarised away. The frozen memory block is not refreshed after compaction.
- **Summaries already produced** (reusable as capture inputs): Agent View row
  summaries, session titles, compaction summaries, acceptance-check verdicts.

## Phase 1 — Rebon-Code: context that keeps its cache

1. **Anthropic caching on by default**, four breakpoints: last tool, system,
   the `messages[0]` runtime block, and the newest message (moving). Opt out
   with `REBON_ANTHROPIC_PROMPT_CACHE=0`. When it is on, server-side
   `clear_tool_uses` clears in large steps (`clear_at_least`) so a sweep is
   rare rather than every few turns.
2. **The date stops breaking the prefix**: `messages[0]` keeps the session's
   start date; a new day is announced by the existing date-change message,
   appended.
3. **Group inbox delivers increments**: the briefing and whole memory once per
   session and after a compaction or resume; afterwards only new entries and
   changed facts.
4. **Compaction refreshes what was frozen**: a compaction already rebuilds the
   history, so it is when `messages[0]` is re-rendered with the current memory
   indexes (no extra cache cost).

## Phase 2 — Rebon-Code: memory that captures itself

1. **Capture pass** on the small model: after a turn that changed something
   (and always before a compaction, at idle, and when a session ends), read the
   new slice of transcript and propose memory upserts — user preferences and
   corrections first, then decisions, conventions, gotchas — through the same
   writer as `SaveMemory` (dedupe keys, `source: auto`), and say so in one
   line. Rate-limited; skipped for sessions that disabled memory.
2. **Recall wired**: the existing side-query picks the memories relevant to the
   prompt; their bodies are appended to the turn (never the prefix), cached by
   the memory set's hash so an unchanged set costs nothing.
3. **Preferences first**: `user`/`feedback` memories lead the index and are
   never cut by the budget before other types.
4. **Consolidation**: the dream task, run at idle, merges duplicates and
   retires stale entries.
5. Smaller fixes: load `paths:` rules when a touched file matches; agent memory
   on the same budget and write rules; `/memory` lists both indexes.

## Status (2026-11-27)

Done, on `main` locally (not pushed):

- `60a7f67` Claude conversations cached by default (system, `messages[0]`,
  moving tail; thinking kept when cached).
- `207a482` group members briefed once per context (polls carry the history).
- `f3f7dd5` runtime context not re-rendered at midnight; refreshed when a
  compacted baseline is installed.
- `a7b4c6a` memory capture: per-turn background pass on the small model,
  `memory-capture` seam, `source: auto_capture`, only where SaveMemory is
  allowed, scheduler-delivered prompts excluded.
- `c07f376` preferences survive the index budget; `/memory` lists both
  indexes.
- `e32ab2e` CI: plane runner survives the test batch; mac-safe group test.

Released as Rebon-Code 1.30.0 (2026-11-27).

Not done from Phase 2: relevance recall (`recall.rs`), dream consolidation,
`paths:` rules, agent memory budget.

## Phase 3 — Rebon: group memory library and router memory

Done (2026-11-27, after 1.30.0):

- **Router project groups** (`rebon_group::router`,
  `rebon_session_runtime::router_group`): a router worker joins its
  project's `router` group in its own process, right after its session is
  bound and before its first turn polls the group inbox; a check run in a
  worker's worktree joins the project's group. Alias from the task title,
  role `router worker: <title>`. The supervisor's digest tick takes workers
  out once a minute when their job failed, stopped, or finished more than an
  hour ago; members the person added are never removed. A router worker's
  briefing says the group is the project's memory across tasks and that
  questions go to the router, not to the person.
- **Group capture at turn end** (`GroupCaptureService` in
  `rebon-instructions`, provider in `plugins/groups/src/capture.rs`, runner
  in `rebon-core/src/query/memory_capture.rs`): after a turn of a session in
  a group, the small model reads the turn (`Task:` for a router or scheduled
  brief, `Person:`, `Assistant:`) beside the group memory and returns up to
  three facts, appended as the member's own `memory` entries (corrections
  supersede). Turn end rather than turn start because a worker's whole task
  is one turn. Skipped when the agent said under 200 characters, when the
  session may not call `group_remember`, or with `REBON_MEMORY_CAPTURE=0`.
  The cursor is per session (`<session>.group-capture.json`), not per group:
  each member distils its own work, which is what reaches the log first.
- **The person's hand on it** (`GroupStore::remember_as_user` /
  `retire_as_user`; desktop memory tab): 添加记忆, and 修改 / 移除 on each
  fact. A retirement is a user memory entry with no text superseding the
  fact; it is left out of the memory, MEMORY.md and group_recall, and a
  member already briefed gets `<group-fact retires=…>` once.

Commits (local, not pushed): reboncode `952cf4c`, `47de36e`, `8a1fb0a`;
desktop `09e8a593f` (needs the reboncode ones: path dependency).

Router long-term memory (asked next, "router 极度需要长时记忆，它本身也要积极记录
memory"):

- **Router capture at turn end** (`MemoryCapture::ask_router` /
  `keep_router`, `ROUTER_CAPTURE_SYSTEM_PROMPT` in the memory plugin, runner
  in `rebon-core/src/query/memory_capture.rs`): every router turn, digests
  included, is read as `Delivered:` / `Person:` / `Router (its own notes):`
  plus a line per call (TellPerson, DispatchWorker, PlanTasks, SaveMemory…;
  lookups skipped). Scopes: `user` (the person), `router` (the router
  workspace's repo memory, which every router session loads), `project`
  (only a directory the turn's calls named). After a turn the person spoke
  in it runs at once; quiet deliveries are read together at most every five
  minutes (`atMs` in `<session>.router-capture.json`). The turn-start
  capture is skipped for the router.
- **Router prompt**: Keeping Memory gains the router's own scope (`repo`
  with no `project`), the router groups, "save in the turn it happens", and
  that the capture is a net, not a reason to wait.
- **ReadMemory scope `group`** with `project`: the project's router group
  MEMORY.md, so the router plans with what its workers kept.
- **Restart handoff** (`rebon_session_runtime::router_handoff`): `rebon
  router start` appends to `/router` a reminder block holding the previous
  router session's last compaction summary and its exchanges with the
  person after it (person lines and TellPerson messages, as said; no model
  call). The first turn is told it replaces a stopped router and to pick up
  what was in flight. The app still shows only `/router`.

Live test (2026-11-27, ollama profile, `deepseek-v4.1-flash:1017`, isolated
`REBON_CONFIG_DIR`): `exec` turns, a router with two projects, a worker and
check per project, a router restart, a burst of five messages and two
passing remarks. What worked: preferences carried into new sessions; the
router saved actively (user rules, its own project map, corrections as
in-place updates); the handoff restart picked up the state in one line; the
router capture asked 3 times over ~6 router turns (quiet deliveries
batched) and kept nothing the router had not; group capture asked once per
worker turn. What it caught, all fixed: capture racing the model's own
SaveMemory (duplicates; now at turn end), all-Chinese titles colliding on
one file name, `target_file` + `project` writing the router's own memory
into a project, pass reports and restatements in group memory.

Proactive saving by the model itself (asked: deepseek should, from the
prompt alone, keep general things in user memory and project things in the
project's memory). Eval: 10 scenarios + 10 held out, each in a fresh
isolated home and project, `rebon exec` on the ollama profile with
`REBON_MEMORY_CAPTURE=0`, scored on scope (user / repo / nothing).

| revision | change | score |
|---|---|---|
| base | lean memory section as it was | 6/10 |
| rev1 | save unasked; what goes in each scope; "holds in another project → user" | 9/10 |
| rev2 | trimmed; "just reply OK limits the reply, not the save" | 18/20 |
| rev3 | save the moment you notice it; gotcha examples | 19/20, 17/20 |
| rev4 | system prompt: "saving memory is never extra work" | 19/20, 16/20 |
| rev5 | + reminder after a message with lasting-statement words | 20/20, 20/20 |

Misses before rev5 were short turns answered without deliberating ("…, just
reply OK") and "said it would save, didn't". The env-var gotcha scored as a
miss is the model's own judgment: its fix (`.cargo/config.toml [env]`) made
the repository record the requirement. The TUI and the desktop fold memory
work into one counted line ("Wrote 1 memory", "Read 2 memories"), a lone
memory call included.

Still open: facts chosen by relevance rather than the newest `MAX_FACTS`;
group and router memory consolidation (dream); relevance recall; long
facts (workers' own `group_remember` is unbounded).

Refined after reading the router code:

- Router workers are ordinary background sessions (SaveMemory allowed), so
  the capture pass already runs for them; their prompts are router briefs
  marked as scheduled, so it keeps nothing from them. The router's own
  conversation with the person is captured to user memory, which a
  restarted router reads back.
- **Router project groups**: every worker the router dispatches into a
  project joins that project's `router` group (created on first use), so
  what one worker keeps with `group_remember` reaches the next worker's
  briefing. Join at launch once the job has a session id; the brief says
  the group exists.
- **Distillation**: facts from the group log (decisions, answered requests)
  captured automatically by the same per-turn pass for Rebon members, with
  a per-group cursor in the group directory.
- The app lets the person add, edit and retire group facts.

1. **Group memory library**: facts captured from the group log automatically
   (decisions, answered requests, conventions) by the same capture pass; the
   user adds, edits and retires facts in the app; recall by relevance rather
   than substring; each member's turn gets the facts relevant to it, not the
   whole memory.
2. **Router memory**: capture runs on the router's conversation with the person
   (preferences, rulings), so it no longer depends on the router choosing to
   save; worker briefs carry the recalled user, repo and group memory
   relevant to the task; a finished worker's summary and verdict are captured
   into repo memory; a router restart opens with a handoff summary of the last
   router session.
3. **Router and groups**: the router can read and write a group's memory, and a
   set of workers it dispatches for one goal shares one.

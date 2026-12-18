# rebon-web-ui

The page `rebon serve` puts in front of the ACP server: an ACP client in
TypeScript (Vite + React). Its layout follows the desktop design in
`reference/Agent Studio v4.dc.html` (session rail, inset conversation
card, timeline rows, composer tray, right workbench); its colours are the
desktop app's slate theme (`app/tools/gen_theme.mjs` is the one colour
source — copy its output, do not invent values); its copy is Chinese or
English (`src/i18n.ts`), following the browser unless set in Settings.

## Copy is generated

`src/i18n.generated.ts` comes out of `i18n/` at the repository root, where the
desktop app's and the mobile app's strings live too. **Do not edit it.** After
changing a `web.` entry there:

```sh
cargo run -p rebon-i18n-gen
```

`cargo test -p rebon-i18n-gen` fails while the checked-in file disagrees with
the source. `src/i18n.ts` spreads the generated dictionaries and adds the one
entry that is code rather than data — see the note at the top of that file.

## Build

```sh
pnpm install --frozen-lockfile
pnpm build          # tsc --noEmit + vite build → dist/
```

`pnpm-lock.yaml` is the lockfile and it is committed. `--frozen-lockfile`
is what makes a rebuild reproducible: it fails rather than quietly
resolving a newer patch release when the lock and `package.json`
disagree. There is deliberately no `package-lock.json` — two lockfiles
over one dependency set drift apart, and this is the one the build uses.

Built and checked with **Node 24.19.0 and pnpm 9.7.1**. From this
lockfile the output is byte-reproducible for `assets/index.css`,
`assets/markdown.js` (marked, highlight.js, DOMPurify) and
`assets/vendor.js` (React). `assets/app.js` is not: minified identifier
assignment and chunk order move between runs, so compare that one by its
string literals rather than by its bytes.

`dist/` is **committed**: `crates/rebon-cli/build.rs` embeds it into the
`rebon` binary with `include_bytes!`, so `cargo build` never needs Node.
After changing the page, rebuild and commit `dist/` with the change.
Output names are fixed (no content hashes) to keep that diff readable.

## Develop

```sh
rebon serve                      # in the workspace you want to drive
pnpm dev                         # http://localhost:5173/?token=<token from rebon serve>
```

`vite.config.ts` proxies `/ws` and `/api` to `127.0.0.1:7700`. Or point a
running server at a build on disk without recompiling Rust:

```sh
rebon serve --web-ui rebon-web-ui/dist
```

## Wire types are generated

`src/acp/types.generated.ts` comes out of the Rust definitions in
`crates/rebon-proto` and `crates/rebon-types`. **Do not edit it.** After
changing one of those Rust types:

```sh
cargo run -p rebon-schema-gen     # rewrites types.generated.ts and schemas/acp-wire.json
```

`cargo test -p rebon-schema-gen` fails while the checked-in files disagree
with the Rust, so a forgotten regeneration is a red test rather than a page
compiling against a shape the server stopped sending.

`src/acp/types.ts` re-exports that file and adds the three things generation
cannot reach, each marked in place: this client's forward-compatibility
leniency about `session/update`, the `/api/*` response shapes (built with
`serde_json::json!` in `crates/rebon-cli/src/serve/api.rs`, so no Rust type
exists to generate from — keep them in step by hand), and `extraText`, a
rebon extension `crates/rebon-cli/src/serve/hosted.rs` reads off raw JSON.

## What talks to what

- `src/acp/client.ts` — JSON-RPC over the WebSocket; `session/*`,
  `_session/steering`, `session/request_permission` answers. The server's
  multiplexer renumbers requests and broadcasts updates, permission
  requests and `_serve/turn` (which session is busy).
- `src/api.ts` — the `/api/*` reads and actions (history, commands, files,
  tasks, skills, agents, MCP, models, usage, rewind, compact).
- `src/store.ts` — one zustand store; every `session/update` is an edit to
  the transcript items.
- `src/commands.ts` — what the page does with a `/` command: run locally,
  become an ACP call, or go to the server as a prompt. A skill is sent with
  `_meta.rebon.skillInvocations` so the engine dispatches the Skill tool.

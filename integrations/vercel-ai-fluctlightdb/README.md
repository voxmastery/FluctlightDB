# @fluctlightdb/vercel-ai

[FluctlightDB](https://github.com/voxmastery/FluctlightDB) long-term memory for the
[Vercel AI SDK](https://ai-sdk.dev/) (`ai` v7), talking to a FluctlightDB brain over the
`fluctlight serve` HTTP API:

- `memoryTools(memory)`: `remember_memory` and `recall_memory` tools for `generateText`,
  `streamText` and agents.
- `memoryMiddleware(memory)`: a language-model middleware (`wrapLanguageModel`) that
  recalls memories for the last user message and adds them as a system message.
- `FluctlightMemory`: the small HTTP client underneath (`remember`, `recall`, `list`,
  `forget`, `health`, `withScope`).

```ts
import { generateText, isStepCount, wrapLanguageModel } from "ai";
import { FluctlightMemory, memoryMiddleware, memoryTools } from "@fluctlightdb/vercel-ai";

const memory = new FluctlightMemory({
  baseUrl: "http://127.0.0.1:8792", // or FLUCTLIGHT_SERVE_URL
  apiKey: process.env.FLUCTLIGHT_API_KEY,
  scope: "user-42",
});

const result = await generateText({
  model: wrapLanguageModel({ model: yourModel, middleware: memoryMiddleware(memory) }),
  tools: memoryTools(memory),
  stopWhen: isStepCount(5),
  prompt: "Plan my week",
});
```

Status: **alpha**, not published to npm (`"private": true`). The package ships TypeScript
sources (`src/*.ts`) and runs on Node's built-in type stripping (Node >= 22.18); use it
from a checkout or copy `src/` into your project. Bundlers that compile TypeScript can
import it directly.

Tested with `ai` 7.1.5, `zod` 4.6.7, Node 24.22, and `fluctlight serve` built from this
repository at 0.5.24 (2026-12-13).

## Running the server

```bash
cargo build --release -p fluctlight-cli
FLUCTLIGHT_API_KEYS=default:<your-key>:admin \
  ./target/release/fluctlight serve --path ./brain --addr 127.0.0.1:8792
```

`fluctlight serve` starts in production mode and refuses to run without authentication;
`FLUCTLIGHT_API_KEYS=<tenant>:<key>:<role>` turns on key auth, and the client sends the
key as `Authorization: Bearer <key>`. The server holds the brain's file lock, so other
processes (CLI, Python SDK) must not open the same brain directory while it runs.

## How memories are stored

| Call | HTTP | Notes |
|---|---|---|
| `remember(text, {scope})` | `POST /api/v1/experience` | episode `context` = `vercel-ai:<scope>` (`contextPrefix` option) |
| `recall(query, {scope, limit})` | `POST /api/v1/activate` | hits filtered to the scope's context; `scope: null` = every scope under the prefix |
| `list({scope})` | `POST /api/v1/query` `list_engrams` | pages through the whole brain; fine for small brains |
| `forget(engramId)` | `POST /api/v1/query` `forget` | |

## Behaviour to know about

- **Recall is FluctlightDB activation, not embeddings.** Memories are found through shared
  words and associations the brain has learned. `score` is the activation value: higher
  is more relevant, no fixed range.
- **Scopes are a naming convention, not access control.** Scope is the episode context.
  Anyone with a key for the server can read every scope; use separate servers or tenants
  for isolation.
- **Near-duplicates are refused.** FluctlightDB's separation gate refuses an episode that
  overlaps too much with an existing one; `remember` then returns `stored: false` with the
  gate's reason, and the existing near-copy is what recall finds. The gate looks at the
  whole brain, so a copy in another scope also blocks it.
- **The middleware runs once per user turn.** It only acts when the prompt ends with a
  user message, so tool-result steps of a multi-step call are not re-augmented. Only text
  parts of the user message are used as the query. `rememberUserMessages: true` also stores
  each user message (after recalling, so a message does not recall itself).

## Example

```bash
FLUCTLIGHT_API_KEYS=default:dev-key:admin ./target/release/fluctlight serve --path /tmp/demo-brain --addr 127.0.0.1:8792 &
cd integrations/vercel-ai-fluctlightdb && npm install
FLUCTLIGHT_SERVE_URL=http://127.0.0.1:8792 FLUCTLIGHT_API_KEY=dev-key node examples/remember-and-recall.ts
```

It stores two facts, recalls them, and runs `generateText` through `memoryMiddleware` with
an echo model (the AI SDK's `MockLanguageModelV4`) that prints the system messages it
received. Replace the echo model with your provider's model for real use.

## Tests

```bash
cargo build --release -p fluctlight-cli     # or set FLUCTLIGHT_BIN
cd integrations/vercel-ai-fluctlightdb
npm install
npm test           # node --test, spawns a real fluctlight serve on a temp brain
npm run typecheck  # tsc --noEmit
```

The tests start a real `fluctlight serve` with API-key auth on a free port and use the
real `generateText` / `wrapLanguageModel`; only the language model is the AI SDK's mock.
They fail (rather than pass vacuously) if the `fluctlight` binary cannot be found.
`node_modules/` is git-ignored.

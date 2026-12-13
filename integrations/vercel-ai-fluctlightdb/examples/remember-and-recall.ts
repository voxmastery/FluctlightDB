/**
 * Runnable example against a running `fluctlight serve`:
 *
 *   FLUCTLIGHT_API_KEYS=default:dev-key:admin fluctlight serve --path /tmp/demo-brain --addr 127.0.0.1:8792
 *   FLUCTLIGHT_SERVE_URL=http://127.0.0.1:8792 FLUCTLIGHT_API_KEY=dev-key node examples/remember-and-recall.ts
 *
 * It stores two facts, recalls them, and runs generateText through memoryMiddleware.
 * The model here is an echo model (the AI SDK's MockLanguageModelV4) that replies with
 * the system messages it received, so you can see what memory was injected; swap in
 * your provider's model to use it for real.
 */
import { generateText, wrapLanguageModel } from "ai";
import { MockLanguageModelV4 } from "ai/test";

import { FluctlightMemory, memoryMiddleware } from "../src/index.ts";

const memory = new FluctlightMemory({ scope: "demo-user" });
if (!(await memory.health())) {
  console.error(`no fluctlight serve at ${memory.baseUrl}; start one first (see the comment at the top)`);
  process.exit(1);
}

for (const fact of ["The user is training for a half marathon in April", "The user is vegetarian"]) {
  const res = await memory.remember(fact);
  console.log(res.stored ? `stored: ${fact}` : `not stored (${res.rejectedReason}): ${fact}`);
}
console.log("recall:", await memory.recall("what is the user training for"));

const echo = new MockLanguageModelV4({
  doGenerate: async (options: any) => ({
    content: [
      {
        type: "text",
        text: options.prompt
          .filter((m: any) => m.role === "system")
          .map((m: any) => m.content)
          .join("\n---\n"),
      },
    ],
    finishReason: { unified: "stop", raw: undefined },
    usage: {
      inputTokens: { total: 0, noCache: 0, cacheRead: undefined, cacheWrite: undefined },
      outputTokens: { total: 0, text: 0, reasoning: undefined },
    },
    warnings: [],
  }),
});

const { text } = await generateText({
  model: wrapLanguageModel({ model: echo, middleware: memoryMiddleware(memory) }),
  system: "You are a running coach.",
  prompt: "Plan my training week for the half marathon",
});
console.log("system messages the model received:\n" + text);

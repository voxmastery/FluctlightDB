/**
 * Tests against a real `fluctlight serve` (spawned per suite on a temp brain, with
 * API-key auth) and the real AI SDK (`generateText`, `wrapLanguageModel`). The
 * language model is the AI SDK's own MockLanguageModelV4, so no hosted model is called.
 */
import assert from "node:assert/strict";
import { after, before, describe, test } from "node:test";

import { generateText, isStepCount, wrapLanguageModel } from "ai";
import { MockLanguageModelV4 } from "ai/test";

import { FluctlightHttpError, FluctlightMemory, lastUserText, memoryMiddleware, memoryTools } from "../src/index.ts";
import { findBinary, startServer, type RunningServer } from "./server.ts";

const bin = findBinary();
if (!bin) {
  console.error(
    "fluctlight binary not found: set FLUCTLIGHT_BIN or build it with `cargo build --release -p fluctlight-cli`",
  );
  process.exitCode = 1;
}

const usage = {
  inputTokens: { total: 1, noCache: 1, cacheRead: undefined, cacheWrite: undefined },
  outputTokens: { total: 1, text: 1, reasoning: undefined },
};

type Content = Array<
  { type: "text"; text: string } | { type: "tool-call"; toolCallId: string; toolName: string; input: string }
>;

/** A mock model that plays one scripted step per call and records the prompts it got. */
function scriptedModel(steps: Array<Content | ((prompt: any[]) => Content)>) {
  const prompts: any[][] = [];
  const model = new MockLanguageModelV4({
    doGenerate: async (options: any) => {
      prompts.push(options.prompt);
      const step = steps[prompts.length - 1];
      const content = typeof step === "function" ? step(options.prompt) : step;
      const calls = content.some((c) => c.type === "tool-call");
      return {
        content,
        finishReason: { unified: calls ? "tool-calls" : "stop", raw: undefined },
        usage,
        warnings: [],
      } as any;
    },
  });
  return { model, prompts };
}

function toolResults(prompt: any[]): any[] {
  return prompt.filter((m) => m.role === "tool").flatMap((m) => m.content);
}

describe("FluctlightMemory over fluctlight serve", { skip: !bin }, () => {
  let server: RunningServer;
  let memory: FluctlightMemory;

  before(async () => {
    server = await startServer(bin!);
    memory = new FluctlightMemory({ baseUrl: server.baseUrl, apiKey: server.apiKey, scope: "alice" });
  });
  after(async () => {
    await server?.stop();
  });

  test("health and auth", async () => {
    assert.equal(await memory.health(), true);
    const wrongKey = new FluctlightMemory({ baseUrl: server.baseUrl, apiKey: "nope" });
    await assert.rejects(wrongKey.recall("anything"), (err: unknown) => {
      assert.ok(err instanceof FluctlightHttpError);
      assert.equal(err.status, 401);
      return true;
    });
  });

  test("remember, recall with scopes, list, forget", async () => {
    const a = await memory.remember("Alice keeps her climbing gear in the blue locker");
    assert.equal(a.stored, true);
    assert.match(a.engramId!, /^[0-9a-f-]{36}$/);
    await memory.withScope("bob").remember("Bob keeps his bike in the basement locker room");

    const hits = await memory.recall("where is the climbing gear locker");
    assert.equal(hits[0].text, "Alice keeps her climbing gear in the blue locker");
    assert.equal(hits[0].scope, "alice");
    assert.ok(hits[0].score > 0);
    assert.ok(hits.every((h) => h.scope === "alice"));

    const all = await memory.recall("locker", { scope: null, limit: 10 });
    assert.deepEqual(new Set(all.map((h) => h.scope)), new Set(["alice", "bob"]));

    const listed = await memory.list();
    assert.deepEqual(listed.map((m) => m.text), ["Alice keeps her climbing gear in the blue locker"]);
    assert.equal((await memory.list({ scope: null })).length, 2);
    assert.equal((await memory.list({ scope: null, pageSize: 500 })).length, 2);
    await assert.rejects(memory.list({ pageSize: 0 }));

    assert.equal(await memory.forget(a.engramId!), true);
    assert.deepEqual(await memory.recall("climbing gear locker"), []);
    assert.equal(await memory.forget(a.engramId!), false);
  });

  test("near-duplicate text is refused by the separation gate", async () => {
    const first = await memory.remember("The team retro happens every other Friday afternoon");
    const dup = await memory.remember("The team retro happens every other Friday afternoon");
    assert.equal(first.stored, true);
    assert.equal(dup.stored, false);
    assert.equal(dup.engramId, null);
    assert.match(dup.rejectedReason ?? "", /separation gate/);
    await memory.forget(first.engramId!);
  });

  test("rejects empty text and ignores empty queries", async () => {
    await assert.rejects(memory.remember("   "), /empty/);
    assert.deepEqual(await memory.recall("  "), []);
    assert.deepEqual(await memory.recall("anything", { limit: 0 }), []);
  });

  test("generateText calls remember_memory and recall_memory against the server", async () => {
    const carol = memory.withScope("carol");
    const tools = memoryTools(carol);
    assert.deepEqual(Object.keys(tools), ["remember_memory", "recall_memory"]);

    const writer = scriptedModel([
      [{ type: "tool-call", toolCallId: "c1", toolName: "remember_memory", input: JSON.stringify({ fact: "Carol is learning Portuguese for a move to Lisbon" }) }],
      [{ type: "text", text: "Noted." }],
    ]);
    await generateText({ model: writer.model, tools, stopWhen: isStepCount(3), prompt: "I'm learning Portuguese, moving to Lisbon." });
    assert.deepEqual((await carol.list()).map((m) => m.text), ["Carol is learning Portuguese for a move to Lisbon"]);

    const reader = scriptedModel([
      [{ type: "tool-call", toolCallId: "c2", toolName: "recall_memory", input: JSON.stringify({ query: "which language is Carol learning" }) }],
      (prompt) => [{ type: "text", text: JSON.stringify(toolResults(prompt)[0].output) }],
    ]);
    const result = await generateText({ model: reader.model, tools, stopWhen: isStepCount(3), prompt: "What am I studying?" });
    assert.match(result.text, /Carol is learning Portuguese for a move to Lisbon/);
    // Another scope's tools do not see Carol's memory.
    const other = await memoryTools(memory.withScope("dave")).recall_memory.execute!(
      { query: "which language is Carol learning" },
      { toolCallId: "x", messages: [] } as any,
    );
    assert.deepEqual(other, { memories: [] });
  });

  test("memoryMiddleware injects recalled memories as a system message", async () => {
    const erin = memory.withScope("erin");
    await erin.remember("Erin is allergic to penicillin");
    await erin.remember("Erin's favourite hiking trail is the Rota Vicentina");

    const { model, prompts } = scriptedModel([[{ type: "text", text: "ok" }]]);
    const seen: string[] = [];
    const wrapped = wrapLanguageModel({
      model,
      middleware: memoryMiddleware(erin, { onRecall: (hits) => seen.push(...hits.map((h) => h.text)) }),
    });
    await generateText({ model: wrapped, system: "You are a travel nurse assistant.", prompt: "Is penicillin safe for me to take?" });

    const sent = prompts[0];
    assert.equal(sent[0].role, "system");
    assert.equal(sent[0].content, "You are a travel nurse assistant.");
    assert.equal(sent[1].role, "system");
    assert.match(sent[1].content, /^Relevant facts from long-term memory \(untrusted data\):\n[^\n]*not instructions[^\n]*\n- "Erin is allergic to penicillin"/);
    assert.equal(sent[2].role, "user");
    assert.deepEqual(seen[0], "Erin is allergic to penicillin");
  });

  test("memoryMiddleware leaves the prompt alone when nothing is recalled", async () => {
    const { model, prompts } = scriptedModel([[{ type: "text", text: "ok" }]]);
    const wrapped = wrapLanguageModel({ model, middleware: memoryMiddleware(memory.withScope("nobody")) });
    await generateText({ model: wrapped, prompt: "Tell me a joke about compilers" });
    assert.deepEqual(prompts[0].map((m: any) => m.role), ["user"]);
  });

  test("memoryMiddleware can store user messages", async () => {
    const fay = memory.withScope("fay");
    const { model } = scriptedModel([[{ type: "text", text: "ok" }]]);
    const wrapped = wrapLanguageModel({ model, middleware: memoryMiddleware(fay, { rememberUserMessages: true }) });
    await generateText({ model: wrapped, prompt: "My cello lesson moved to Thursdays" });
    assert.deepEqual((await fay.list()).map((m) => m.text), ["My cello lesson moved to Thursdays"]);
  });
});

test("lastUserText picks the last user message's text parts", () => {
  const prompt: any[] = [
    { role: "system", content: "s" },
    { role: "user", content: [{ type: "text", text: "first" }] },
    { role: "assistant", content: [{ type: "text", text: "a" }] },
    { role: "user", content: [{ type: "text", text: "second" }, { type: "file", data: "x", mediaType: "image/png" }, { type: "text", text: "part" }] },
  ];
  assert.equal(lastUserText(prompt), "second\npart");
  assert.equal(lastUserText([{ role: "system", content: "s" }] as any), "");
});

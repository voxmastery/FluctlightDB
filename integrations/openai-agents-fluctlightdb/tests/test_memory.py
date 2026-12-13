"""FluctlightSession / memory tools against a real brain and the real Agents SDK Runner.

The LLM is replaced by a scripted ``agents.models.interface.Model`` so the
tests run offline; everything else (Runner, session replay, tool dispatch,
FluctlightDB) is the real code.
"""

from __future__ import annotations

import asyncio
import json
from typing import Any

import pytest
from agents import Agent, Runner, set_tracing_disabled
from agents.items import ModelResponse
from agents.memory import Session
from agents.models.interface import Model
from agents.usage import Usage
from openai.types.responses import ResponseFunctionToolCall, ResponseOutputMessage, ResponseOutputText

from openai_agents_fluctlightdb import FluctlightAgentMemory, FluctlightSession, item_text

# Offline tests: no trace export to the OpenAI backend.
set_tracing_disabled(True)


def _msg(text: str) -> ResponseOutputMessage:
    return ResponseOutputMessage(
        id="msg_1", type="message", role="assistant", status="completed",
        content=[ResponseOutputText(type="output_text", text=text, annotations=[])],
    )


def _call(name: str, args: dict[str, Any], call_id: str) -> ResponseFunctionToolCall:
    return ResponseFunctionToolCall(
        type="function_call", name=name, arguments=json.dumps(args), call_id=call_id, id=f"fc_{call_id}"
    )


class ScriptedModel(Model):
    """Returns queued outputs in order and records every input it was given."""

    def __init__(self, turns: list[list[Any]]) -> None:
        self.turns = list(turns)
        self.inputs: list[Any] = []

    async def get_response(self, system_instructions, input, model_settings, tools, output_schema,
                           handoffs, tracing, *, previous_response_id=None, conversation_id=None,
                           prompt=None, **kwargs):
        self.inputs.append(input)
        return ModelResponse(output=self.turns.pop(0), usage=Usage(), response_id=None)

    def stream_response(self, *args, **kwargs):  # pragma: no cover - not used
        raise NotImplementedError


@pytest.fixture
def memory(tmp_path):
    m = FluctlightAgentMemory(tmp_path / "mem")
    yield m
    m.close()


def test_session_satisfies_protocol(memory):
    assert isinstance(memory.session("s"), Session)


def test_item_text_shapes():
    assert item_text({"role": "user", "content": "hi"}) == ("user", "hi")
    assert item_text({"type": "message", "role": "assistant",
                      "content": [{"type": "output_text", "text": "a"}, {"type": "output_text", "text": "b"}]}) == (
        "assistant", "a\nb")
    assert item_text({"type": "function_call", "name": "x", "arguments": "{}", "call_id": "c"}) == (None, "")
    assert item_text("not a dict") == (None, "")


def test_session_crud_and_limits(memory):
    s = memory.session("chat-1")

    async def run():
        assert await s.get_items() == []
        await s.add_items([
            {"role": "user", "content": "My laptop is a ThinkPad X1 Carbon"},
            {"role": "assistant", "content": "Noted, a ThinkPad X1 Carbon."},
            {"type": "function_call", "name": "lookup", "arguments": "{}", "call_id": "c1"},
            {"role": "user", "content": "I also own a Raspberry Pi 5"},
        ])
        all_items = await s.get_items()
        last2 = await s.get_items(limit=2)
        none = await s.get_items(limit=0)
        popped = await s.pop_item()
        after_pop = await s.get_items()
        return all_items, last2, none, popped, after_pop

    all_items, last2, none, popped, after_pop = asyncio.run(run())
    assert [i.get("content") for i in all_items][0] == "My laptop is a ThinkPad X1 Carbon"
    assert len(all_items) == 4 and all_items[2]["type"] == "function_call"
    assert last2 == all_items[2:]
    assert none == []
    assert popped == {"role": "user", "content": "I also own a Raspberry Pi 5"}
    assert after_pop == all_items[:3]
    # The popped message's episode is gone from the brain.
    assert all("Raspberry" not in h["text"] for h in memory.recall("Raspberry Pi"))


def test_session_settings_limit_is_default(memory):
    s = memory.session("lim", session_settings={"limit": 1})
    asyncio.run(s.add_items([{"role": "user", "content": "one"}, {"role": "user", "content": "two"}]))
    assert asyncio.run(s.get_items()) == [{"role": "user", "content": "two"}]
    assert len(asyncio.run(s.get_items(limit=5))) == 2


def test_clear_session_only_touches_that_session(memory):
    a, b = memory.session("a"), memory.session("b")
    asyncio.run(a.add_items([{"role": "user", "content": "Session A talks about sailing boats in Kiel"}]))
    asyncio.run(b.add_items([{"role": "user", "content": "Session B talks about mountain huts in Tyrol"}]))
    asyncio.run(a.clear_session())
    assert asyncio.run(a.get_items()) == []
    assert len(asyncio.run(b.get_items())) == 1
    assert memory.recall("sailing boats Kiel") == []
    assert [h["session_id"] for h in memory.recall("mountain huts Tyrol")] == ["b"]


def test_recall_across_and_within_sessions(memory):
    asyncio.run(memory.session("s1").add_items([{"role": "user", "content": "Our CI runs on Buildkite with eight agents"}]))
    asyncio.run(memory.session("s2").add_items([{"role": "assistant", "content": "Buildkite agents autoscale on spot instances"}]))
    across = memory.recall("Buildkite agents", limit=5)
    assert {h["session_id"] for h in across} == {"s1", "s2"}
    assert all(h["kind"] == "message" for h in across)
    within = asyncio.run(memory.session("s2").recall("Buildkite agents"))
    assert [h["session_id"] for h in within] == ["s2"]
    assert within[0]["role"] == "assistant"


def test_facts_remember_recall_forget(memory):
    r = memory.remember("The user's preferred deploy region is eu-west-1", scope="u1")
    memory.remember("The user's cat is called Miso", scope="u2")
    assert r["stored_in_brain"] is True
    hits = memory.recall("which deploy region does the user prefer", scope="u1")
    assert hits[0]["text"] == "The user's preferred deploy region is eu-west-1"
    assert hits[0]["kind"] == "fact" and hits[0]["scope"] == "u1"
    assert memory.recall("cat called Miso", scope="u1") == []
    assert memory.forget_fact(r["id"]) is True
    assert memory.recall("deploy region", scope="u1") == []
    assert [f["text"] for f in memory.facts()] == ["The user's cat is called Miso"]
    with pytest.raises(ValueError):
        memory.remember("   ")


def test_duplicate_fact_is_kept_and_still_recalled(memory):
    memory.remember("Backups are stored in the Frankfurt bucket")
    dup = memory.remember("Backups are stored in the Frankfurt bucket")
    assert dup["stored_in_brain"] is False
    assert memory.gate_rejections == 1
    assert len(memory.facts()) == 2
    assert memory.recall("Frankfurt bucket backups")[0]["text"] == "Backups are stored in the Frankfurt bucket"


def test_persists_across_reopen(tmp_path):
    path = tmp_path / "p"
    s = FluctlightSession("chat", path)
    asyncio.run(s.add_items([{"role": "user", "content": "The Wi-Fi at the studio is called Orchard"}]))
    s.close()
    s2 = FluctlightSession("chat", path)
    try:
        assert asyncio.run(s2.get_items()) == [{"role": "user", "content": "The Wi-Fi at the studio is called Orchard"}]
        assert asyncio.run(s2.recall("studio wifi name Orchard"))[0]["text"].endswith("Orchard")
    finally:
        s2.close()


def test_runner_replays_session_history(memory):
    model = ScriptedModel([[_msg("Hi Dana, nice to meet you.")], [_msg("Your name is Dana.")]])
    agent = Agent(name="assistant", instructions="Be brief.", model=model)
    session = memory.session("conv-1")

    async def run():
        await Runner.run(agent, "Hi, my name is Dana.", session=session)
        result = await Runner.run(agent, "What is my name?", session=session)
        return result

    result = asyncio.run(run())
    assert result.final_output == "Your name is Dana."
    second_input = model.inputs[1]
    texts = [item_text(i)[1] for i in second_input]
    assert texts[:3] == ["Hi, my name is Dana.", "Hi Dana, nice to meet you.", "What is my name?"]
    stored = asyncio.run(session.get_items())
    assert len(stored) == 4
    assert memory.recall("Dana name")[0]["session_id"] == "conv-1"


def test_runner_dispatches_memory_tools(memory):
    tools = memory.tools(scope="dana")
    assert [t.name for t in tools] == ["remember_memory", "recall_memory"]

    writer = ScriptedModel([
        [_call("remember_memory", {"text": "Dana is vegetarian and avoids mushrooms"}, "c1")],
        [_msg("Got it.")],
    ])
    reader = ScriptedModel([
        [_call("recall_memory", {"query": "what food does Dana avoid"}, "c2")],
        [_msg("Dana avoids mushrooms.")],
    ])

    async def run():
        await Runner.run(Agent(name="w", model=writer, tools=tools), "Remember I'm vegetarian, no mushrooms.")
        return await Runner.run(Agent(name="r", model=reader, tools=tools), "Plan my dinner.")

    result = asyncio.run(run())
    assert result.final_output == "Dana avoids mushrooms."
    assert memory.facts("dana")[0]["text"] == "Dana is vegetarian and avoids mushrooms"
    # The reader's second model call saw the recall tool's real output.
    tool_outputs = [i for i in reader.inputs[1] if isinstance(i, dict) and i.get("type") == "function_call_output"]
    assert tool_outputs and "Dana is vegetarian and avoids mushrooms" in str(tool_outputs[0]["output"])

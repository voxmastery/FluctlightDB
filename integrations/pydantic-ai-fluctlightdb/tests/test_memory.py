"""memory_toolset against a real FluctlightDB brain and a real PydanticAI Agent.

The LLM is PydanticAI's own ``FunctionModel``, scripted per test, so the runs
are offline; the agent loop, tool dispatch, instructions and FluctlightDB are real.
"""

from __future__ import annotations

import pytest
from pydantic_ai import Agent
from pydantic_ai.messages import ModelMessage, ModelRequest, ModelResponse, TextPart, ToolCallPart, ToolReturnPart
from pydantic_ai.models.function import AgentInfo, FunctionModel

from pydantic_ai_fluctlightdb import FluctlightDeps, FluctlightMemory, memory_toolset


@pytest.fixture
def memory(tmp_path):
    m = FluctlightMemory(tmp_path / "mem")
    yield m
    m.close()


def _tool_returns(messages: list[ModelMessage]) -> list[ToolReturnPart]:
    return [p for m in messages if isinstance(m, ModelRequest) for p in m.parts if isinstance(p, ToolReturnPart)]


def scripted(*steps):
    """A FunctionModel that plays one step per model call; a step is a part list or a callable."""
    calls: list[tuple[list[ModelMessage], AgentInfo]] = []

    def fn(messages: list[ModelMessage], info: AgentInfo) -> ModelResponse:
        calls.append((messages, info))
        step = steps[len(calls) - 1]
        parts = step(messages, info) if callable(step) else step
        return ModelResponse(parts=parts)

    model = FunctionModel(fn)
    model.calls = calls  # type: ignore[attr-defined]
    return model


def test_remember_recall_forget_and_scopes(memory):
    a = memory.remember("Priya's team ships the mobile app every second Wednesday", scope="priya")
    memory.remember("Tom prefers async standups over video calls", scope="tom")
    assert a["stored_in_brain"]
    hits = memory.recall("when does the mobile app ship", scope="priya")
    assert hits[0]["text"].startswith("Priya's team ships")
    assert memory.recall("when does the mobile app ship", scope="tom") == []
    assert {h["scope"] for h in memory.recall("standups video calls mobile app", scope=None)} == {"priya", "tom"}
    assert memory.forget(a["id"]) is True
    assert memory.forget(a["id"]) is False
    assert memory.recall("mobile app ship", scope="priya") == []
    assert memory.clear("tom") == 1
    assert memory.facts() == []


def test_duplicate_fact_kept_in_sidecar(memory):
    memory.remember("The VPN endpoint is vpn.example.internal")
    dup = memory.remember("The VPN endpoint is vpn.example.internal")
    assert dup["stored_in_brain"] is False and memory.gate_rejections == 1
    assert len(memory.facts()) == 2
    assert memory.recall("VPN endpoint")[0]["text"] == "The VPN endpoint is vpn.example.internal"


def test_agent_remembers_then_recalls_via_tools(memory):
    toolset = memory_toolset(memory, scope="u1", auto_recall=False)

    writer = scripted(
        [ToolCallPart("remember_memory", {"fact": "The user runs Arch Linux on a Framework laptop"}, tool_call_id="t1")],
        [TextPart("Saved.")],
    )
    Agent(writer, toolsets=[toolset]).run_sync("FYI I run Arch on my Framework laptop.")
    assert memory.facts("u1")[0]["text"] == "The user runs Arch Linux on a Framework laptop"

    def answer(messages, info):
        returned = _tool_returns(messages)[-1].content
        return [TextPart(f"From memory: {returned}")]

    reader = scripted(
        [ToolCallPart("recall_memory", {"query": "which Linux distribution does the user run"}, tool_call_id="t2")],
        answer,
    )
    result = Agent(reader, toolsets=[toolset]).run_sync("What OS do I use?")
    assert "Arch Linux on a Framework laptop" in result.output
    # The tool schema the model saw is the documented one.
    tools = {t.name: t for t in reader.calls[0][1].function_tools}
    assert set(tools) == {"remember_memory", "recall_memory"}
    assert tools["recall_memory"].parameters_json_schema["required"] == ["query"]


def test_auto_recall_puts_relevant_facts_in_instructions(memory):
    memory.remember("The user's daughter is called Ines and loves astronomy", scope="u2")
    memory.remember("The user drives an electric Kia", scope="u2")
    memory.remember("Another user's daughter is called Zoe", scope="other")

    model = scripted([TextPart("ok")])
    Agent(model, toolsets=[memory_toolset(memory, scope="u2")]).run_sync("Gift ideas for my daughter?")
    instructions = model.calls[0][1].instructions or ""
    assert "Relevant facts from long-term memory:" in instructions
    assert "Ines and loves astronomy" in instructions
    assert "Zoe" not in instructions


def test_auto_recall_adds_nothing_without_hits(memory):
    model = scripted([TextPart("ok")])
    Agent(model, instructions="Be brief.", toolsets=[memory_toolset(memory)]).run_sync("hello there")
    assert "long-term memory" not in (model.calls[0][1].instructions or "")


def test_memory_and_scope_from_deps(memory):
    toolset = memory_toolset()  # unbound: uses ctx.deps
    agent = Agent(
        scripted(
            [ToolCallPart("remember_memory", {"fact": "Kenji is learning the cello"}, tool_call_id="a")],
            [TextPart("noted")],
        ),
        deps_type=FluctlightDeps,
        toolsets=[toolset],
    )
    agent.run_sync("I'm learning the cello", deps=FluctlightDeps(memory=memory, scope="kenji"))
    assert memory.facts("kenji")[0]["text"] == "Kenji is learning the cello"

    model = scripted([TextPart("ok")])
    Agent(model, deps_type=FluctlightDeps, toolsets=[toolset]).run_sync(
        "what instrument am I learning, the cello?", deps=FluctlightDeps(memory=memory, scope="kenji")
    )
    assert "Kenji is learning the cello" in (model.calls[0][1].instructions or "")


def test_unbound_toolset_without_memory_deps_fails_loudly():
    model = scripted([ToolCallPart("recall_memory", {"query": "x"}, tool_call_id="z")], [TextPart("never")])
    with pytest.raises(RuntimeError, match="has no memory"):
        Agent(model, toolsets=[memory_toolset(auto_recall=False)]).run_sync("hi")


def test_persists_across_reopen(tmp_path):
    with FluctlightMemory(tmp_path / "p") as m:
        m.remember("The garage door code changed in November")
    with FluctlightMemory(tmp_path / "p") as m2:
        assert m2.recall("garage door code")[0]["text"] == "The garage door code changed in November"

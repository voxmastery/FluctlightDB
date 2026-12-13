"""OpenAI Agents SDK agent with a FluctlightDB session and memory tools.

With OPENAI_API_KEY set, runs a real agent twice: the first run stores a fact
with the remember_memory tool, the second run (a new session) looks it up with
recall_memory. Without a key it exercises the same memory offline (session
items + remember/recall) so you can see what gets stored.

    python examples/chat_with_memory.py [MEMORY_DIR]
"""

from __future__ import annotations

import asyncio
import os
import sys
import tempfile

from openai_agents_fluctlightdb import FluctlightAgentMemory


async def with_llm(memory: FluctlightAgentMemory) -> None:
    from agents import Agent, Runner

    extra = {"model": os.environ["OPENAI_MODEL"]} if os.environ.get("OPENAI_MODEL") else {}
    agent = Agent(
        name="assistant",
        instructions=(
            "You are a concise assistant. When the user tells you a lasting fact about "
            "themselves, call remember_memory. Before answering questions about the user, "
            "call recall_memory."
        ),
        tools=memory.tools(scope="demo-user"),
        **extra,  # OPENAI_MODEL overrides the SDK's default model
    )
    first = await Runner.run(agent, "I'm allergic to cashews, please keep that in mind.",
                             session=memory.session("monday"))
    print("run 1:", first.final_output)
    second = await Runner.run(agent, "Suggest a snack for me.", session=memory.session("tuesday"))
    print("run 2:", second.final_output)


async def offline(memory: FluctlightAgentMemory) -> None:
    session = memory.session("monday")
    await session.add_items([
        {"role": "user", "content": "I'm allergic to cashews, please keep that in mind."},
        {"role": "assistant", "content": "Noted: no cashews."},
    ])
    memory.remember("The user is allergic to cashews", scope="demo-user")
    print("session items:", await session.get_items())
    for hit in memory.recall("what is the user allergic to", scope="demo-user"):
        print("recall:", hit)


def main() -> None:
    path = sys.argv[1] if len(sys.argv) > 1 else tempfile.mkdtemp(prefix="oa-fluct-")
    with FluctlightAgentMemory(path) as memory:
        if os.environ.get("OPENAI_API_KEY"):
            asyncio.run(with_llm(memory))
        else:
            print("OPENAI_API_KEY not set: running the memory side only.")
            asyncio.run(offline(memory))
        print("facts:", memory.facts())
    print("memory dir:", path)


if __name__ == "__main__":
    main()

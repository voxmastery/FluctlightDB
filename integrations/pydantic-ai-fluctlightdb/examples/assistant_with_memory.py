"""PydanticAI agent with FluctlightDB long-term memory, per-user scopes via deps.

Set PYDANTIC_AI_MODEL to any model string PydanticAI accepts (plus its provider
API key) to run against a real LLM. Without it, the example runs offline with
PydanticAI's FunctionModel and prints the memory instructions the model would see.

    python examples/assistant_with_memory.py [MEMORY_DIR]
"""

from __future__ import annotations

import os
import sys
import tempfile

from pydantic_ai import Agent
from pydantic_ai.messages import ModelResponse, TextPart
from pydantic_ai.models.function import AgentInfo, FunctionModel

from pydantic_ai_fluctlightdb import FluctlightDeps, FluctlightMemory, memory_toolset


def offline_model() -> FunctionModel:
    def respond(messages, info: AgentInfo) -> ModelResponse:
        return ModelResponse(parts=[TextPart(f"[offline] instructions seen:\n{info.instructions}")])

    return FunctionModel(respond)


def main() -> None:
    path = sys.argv[1] if len(sys.argv) > 1 else tempfile.mkdtemp(prefix="pai-fluct-")
    model = os.environ.get("PYDANTIC_AI_MODEL") or offline_model()
    agent = Agent(
        model,
        deps_type=FluctlightDeps,
        instructions="You are a helpful assistant. Store lasting user facts with remember_memory.",
        toolsets=[memory_toolset()],  # memory + scope come from deps on each run
    )
    with FluctlightMemory(path) as memory:
        memory.remember("Lena is training for the Berlin marathon in September", scope="lena")
        memory.remember("Lena is vegetarian", scope="lena")
        memory.remember("Omar is vegan and allergic to soy", scope="omar")
        for user, prompt in [("lena", "Plan a dinner for my marathon training"),
                             ("omar", "Plan a vegan dinner for me")]:
            result = agent.run_sync(prompt, deps=FluctlightDeps(memory=memory, scope=user))
            print(f"--- {user}: {prompt}\n{result.output}\n")
    print("memory dir:", path)


if __name__ == "__main__":
    main()

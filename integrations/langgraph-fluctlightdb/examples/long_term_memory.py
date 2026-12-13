"""Runnable LangGraph example: long-term memory across threads in a FluctlightDB brain.

No LLM is needed. The graph stores lines that start with "remember:" and, for
any other message, recalls the most relevant stored facts for that user.

    python examples/long_term_memory.py [MEMORY_DIR]
"""

from __future__ import annotations

import sys
import tempfile
from typing import TypedDict

from langgraph.graph import END, START, StateGraph
from langgraph.store.base import BaseStore

from langgraph_fluctlightdb import FluctlightStore


class State(TypedDict):
    user_id: str
    message: str
    answer: str


def respond(state: State, *, store: BaseStore) -> dict:
    ns = ("facts", state["user_id"])
    msg = state["message"]
    if msg.startswith("remember:"):
        fact = msg.removeprefix("remember:").strip()
        key = f"fact-{len(store.search(ns, limit=1000))}"
        store.put(ns, key, {"text": fact})
        return {"answer": f"stored {key}"}
    hits = store.search(ns, query=msg, limit=2)
    if not hits:
        return {"answer": "nothing remembered yet"}
    return {"answer": " | ".join(f"{h.value['text']} (score {h.score:.2f})" for h in hits)}


def main() -> None:
    path = sys.argv[1] if len(sys.argv) > 1 else tempfile.mkdtemp(prefix="lg-fluct-")
    graph = StateGraph(State)
    graph.add_node("respond", respond)
    graph.add_edge(START, "respond")
    graph.add_edge("respond", END)
    with FluctlightStore(path) as store:
        app = graph.compile(store=store)
        for message in [
            "remember: my sister's birthday is on March 3rd",
            "remember: I prefer aisle seats on long flights",
            "remember: the wifi password at the cabin is on the fridge",
            "when is my sister's birthday?",
            "what seats do I like on flights?",
        ]:
            out = app.invoke({"user_id": "demo", "message": message, "answer": ""})
            print(f"> {message}\n  {out['answer']}")
        print("store stats:", store.stats())
    print("memory dir:", path)


if __name__ == "__main__":
    main()

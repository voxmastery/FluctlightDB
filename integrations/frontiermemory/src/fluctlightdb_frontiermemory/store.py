"""FluctlightDB ingestion: one real brain holding trajectory summaries and key turns."""

from __future__ import annotations

import json
import shutil
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any

from .normalize import Trajectory


def summarize(traj: Trajectory, outcome: str, limit: int = 1200) -> str:
    tools = [t.tool_name for t in traj.tool_calls() if t.tool_name]
    tool_seq = ", ".join(dict.fromkeys(tools))[:300]
    parts = [
        f"task: {traj.task[:500]}",
        f"tools: {tool_seq}" if tool_seq else "",
        f"final: {traj.final_answer[:300]}" if traj.final_answer else "",
        f"outcome ({outcome}): {traj.trailing_user[:300]}" if traj.trailing_user else f"outcome: {outcome}",
    ]
    return " | ".join(p for p in parts if p)[:limit]


@dataclass
class BrainStore:
    path: Path
    embedder: Any = None
    brain: Any = None
    report: dict = field(default_factory=dict)
    engrams: dict[str, str] = field(default_factory=dict)

    def open(self) -> "BrainStore":
        from fluctlightdb import brain as brain_mod

        if self.path.exists():
            shutil.rmtree(self.path)
        self.path.parent.mkdir(parents=True, exist_ok=True)
        self.brain = brain_mod.connect_brain(str(self.path))
        try:
            self.brain.set_auto_consolidate(False)
        except Exception:
            pass
        return self

    def _vec(self, text: str) -> list[float] | None:
        if self.embedder is None:
            return None
        try:
            return list(self.embedder.encode(text))
        except Exception:
            return None

    def ingest(self, traj: Trajectory, outcome: str, cluster_id: str) -> None:
        summary = summarize(traj, outcome)
        salience = {"pass": 0.8, "fail": 0.6}.get(outcome, 0.5)
        res = self.brain.experience(
            summary,
            context=cluster_id,
            salience=salience,
            outcome=outcome,
            doc_id=traj.doc_id,
            chunk_id="summary",
            source_uri=f"evidence://inputs/{traj.doc_id}",
            semantic_vector=self._vec(summary),
        )
        if isinstance(res, dict) and res.get("engram_id"):
            self.engrams[traj.doc_id] = res["engram_id"]
        # Key turns: user corrections / preference statements.
        for i, corr in enumerate(traj.corrections()[:6]):
            self.brain.experience(
                f"user feedback: {corr[:600]}",
                context=cluster_id,
                salience=0.7,
                outcome=outcome,
                doc_id=traj.doc_id,
                chunk_id=f"user-{i}",
                semantic_vector=self._vec(corr[:600]),
            )
        # Key turns: tool calls (procedural trace), capped.
        for i, call in enumerate(traj.tool_calls()[:8]):
            text = f"tool {call.tool_name}: {(call.tool_args or '')[:300]}"
            try:
                self.brain.observe_tool(call.tool_name or "tool", text, context=cluster_id, salience=0.5)
            except Exception:
                self.brain.experience(text, context=cluster_id, salience=0.4, outcome=outcome, doc_id=traj.doc_id, chunk_id=f"tool-{i}")

    def consolidate(self) -> dict:
        out: dict[str, Any] = {}
        try:
            out["sleep"] = self.brain.sleep()
        except Exception as exc:
            out["sleep_error"] = repr(exc)
        try:
            out["consolidate"] = self.brain.consolidate()
        except Exception as exc:
            out["consolidate_error"] = repr(exc)
        try:
            st = self.brain.status()
            out["status"] = {k: st.get(k) for k in ("engrams", "experiences", "sleep_cycles", "stage", "synapses") if k in st}
        except Exception as exc:
            out["status_error"] = repr(exc)
        self.report = out
        return out

    def recall(self, cue: str, limit: int = 8) -> list[dict]:
        try:
            res = self.brain.recall(cue, limit=limit, semantic_vector=self._vec(cue))
            return list(res.get("hits") or [])
        except Exception:
            return []

    def recall_lanes(self, cue: str) -> list[str]:
        try:
            return list(self.brain.recall(cue, limit=3, semantic_vector=self._vec(cue)).get("lanes_used") or [])
        except Exception:
            return []

    def cortex(self, cue: str, limit: int = 12) -> list[Any]:
        try:
            return list(self.brain.cortex_facts(cue, limit=limit) or [])
        except Exception:
            return []

    def resolve(self, cue: str) -> dict:
        """Conflict lattice: provenance + recency arbitration between disagreeing traces."""
        try:
            return dict(self.brain.resolve(cue, self._vec(cue)) or {})
        except Exception as exc:
            return {"error": repr(exc)}

    def dump_report(self, path: Path) -> None:
        path.write_text(json.dumps(self.report, indent=2, default=str) + "\n", encoding="utf-8")

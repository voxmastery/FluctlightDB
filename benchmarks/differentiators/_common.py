"""Shared helpers for the D1/D2 differentiator harnesses (LoCoMo loading, load average)."""
from __future__ import annotations

import json
import os
from pathlib import Path

DEFAULT_LOCOMO = os.environ.get("LOCOMO_JSON", "/workspace/fl-evals/data/locomo10.json")


def load_locomo(path: str = DEFAULT_LOCOMO) -> list[dict]:
    return json.loads(Path(path).read_text())


def flatten_turns(data: list[dict], n: int) -> list[dict]:
    """First ``n`` real LoCoMo turns, in conversation/session order."""
    out: list[dict] = []
    for conv in data:
        c = conv["conversation"]
        sessions = sorted(
            (k for k in c if k.startswith("session_") and isinstance(c[k], list)),
            key=lambda k: int(k.split("_")[1]),
        )
        for sk in sessions:
            date = c.get(f"{sk}_date_time", "")
            for t in c[sk]:
                out.append(
                    {
                        "sample_id": conv["sample_id"],
                        "dia_id": t["dia_id"],
                        "text": f"[{date}] {t['speaker']}: {t['text']}",
                    }
                )
                if len(out) >= n:
                    return out
    return out


def questions_for(data: list[dict], turns: list[dict]) -> list[dict]:
    """LoCoMo QA whose evidence turns are *all* inside the ingested slice."""
    have = {(t["sample_id"], t["dia_id"]) for t in turns}
    qs = []
    for conv in data:
        sid = conv["sample_id"]
        for qa in conv["qa"]:
            ev = [e.strip() for e in qa.get("evidence", []) if e and e.strip()]
            if not ev or "answer" not in qa:
                continue  # skip adversarial (cat 5) items with no answer
            if all((sid, e) in have for e in ev):
                qs.append({"sample_id": sid, "question": qa["question"], "evidence": ev,
                           "category": qa.get("category")})
    return qs


def ctx_key(t: dict) -> str:
    return f"{t['sample_id']}|{t['dia_id']}"


def loadavg() -> list[float]:
    return [round(x, 2) for x in os.getloadavg()]

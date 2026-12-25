"""Token and cost ledger for synthesis calls.

Every model call (real or mocked) is appended as one JSON line and summed.
Offline runs record zero calls and $0. The summary is written next to the
driver logs so the Harbor adapter can copy it into the agent context metadata.
"""

from __future__ import annotations

import json
import time
from dataclasses import asdict, dataclass, field
from pathlib import Path

# USD per 1M tokens (input, output), OpenRouter list prices recorded 25 Dec 2026.
# Used only when the provider response does not include a cost.
PRICE_TABLE: dict[str, tuple[float, float]] = {
    "deepseek/deepseek-v4.1-flash-1214": (0.01, 0.12),
    "anthropic/claude-haiku-5.5": (0.10, 0.50),
    "moonshotai/kimi-k3.1-pro": (0.30, 8.00),
}


@dataclass
class CallRecord:
    purpose: str
    model: str
    input_tokens: int
    output_tokens: int
    cached_tokens: int = 0
    cost_usd: float = 0.0
    cost_source: str = "none"  # provider | price_table | none
    ok: bool = True
    error: str | None = None
    ts: float = field(default_factory=time.time)


class CostLedger:
    def __init__(self, path: Path | None = None, mode: str = "offline") -> None:
        self.path = Path(path) if path else None
        self.mode = mode
        self.calls: list[CallRecord] = []
        if self.path:
            self.path.parent.mkdir(parents=True, exist_ok=True)

    def estimate_cost(self, model: str, input_tokens: int, output_tokens: int) -> tuple[float, str]:
        key = model.lower()
        if key in PRICE_TABLE:
            pin, pout = PRICE_TABLE[key]
            return (input_tokens * pin + output_tokens * pout) / 1_000_000, "price_table"
        return 0.0, "none"

    def record(self, rec: CallRecord) -> CallRecord:
        self.calls.append(rec)
        if self.path:
            with self.path.open("a", encoding="utf-8") as fh:
                fh.write(json.dumps(asdict(rec)) + "\n")
        return rec

    def summary(self) -> dict:
        return {
            "mode": self.mode,
            "calls": len(self.calls),
            "failed_calls": sum(1 for c in self.calls if not c.ok),
            "input_tokens": sum(c.input_tokens for c in self.calls),
            "cached_tokens": sum(c.cached_tokens for c in self.calls),
            "output_tokens": sum(c.output_tokens for c in self.calls),
            "cost_usd": round(sum(c.cost_usd for c in self.calls), 6),
            "models": sorted({c.model for c in self.calls}),
        }

    def write_summary(self, path: Path) -> dict:
        s = self.summary()
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(json.dumps(s, indent=2) + "\n", encoding="utf-8")
        return s

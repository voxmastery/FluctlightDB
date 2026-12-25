"""Pluggable rule-card synthesizers.

* ``OfflineSynthesizer`` (Milestone 0, $0): deterministic. Turns the contrastive
  pass/fail diff, user corrections and FluctlightDB crystallized patterns into an
  imperative SKILL.md card. No network.
* ``OpenRouterSynthesizer`` (Milestone 1): OpenAI-compatible chat client for
  OpenRouter (``OPENROUTER_API_KEY``) or any provider base URL. Logs tokens and
  cost to the ledger. Falls back to the offline card if a call fails or the
  reply breaks the memory rules.
"""

from __future__ import annotations

import json
import os
import re
import urllib.error
import urllib.request
from dataclasses import dataclass, field
from typing import Any, Callable, Protocol

from .ledger import CallRecord, CostLedger

MAX_CARD_CHARS = 18_000


@dataclass
class ClusterEvidence:
    cluster_id: str
    slug: str
    title: str
    keywords: list[str]
    n_pass: int
    n_fail: int
    n_unknown: int
    repos: list[str] = field(default_factory=list)
    task_examples: list[str] = field(default_factory=list)
    pass_behaviors: list[str] = field(default_factory=list)   # imperative, abstracted
    fail_behaviors: list[str] = field(default_factory=list)   # abstracted failure modes
    user_rules: list[str] = field(default_factory=list)       # preferences / corrections from users
    superseded: list[str] = field(default_factory=list)       # older preferences replaced later
    checks: list[str] = field(default_factory=list)
    crystallized: list[str] = field(default_factory=list)     # FluctlightDB cortex / recall patterns
    formats: list[str] = field(default_factory=list)


@dataclass
class RuleCard:
    slug: str
    name: str
    description: str
    body: str
    synthesizer: str

    def render(self) -> str:
        desc = self.description.replace("\n", " ").replace('"', "'")
        return f"---\nname: {self.slug}\ndescription: \"{desc}\"\n---\n\n{self.body.strip()}\n"


class Synthesizer(Protocol):
    name: str

    def synthesize(self, ev: ClusterEvidence) -> RuleCard: ...


# --------------------------------------------------------------------------
# sanitising: never copy patches, diffs or long verbatim artifacts
# --------------------------------------------------------------------------

_DIFF_LINE = re.compile(r"^(?:diff --git|index [0-9a-f]{6,}|\+\+\+ |--- |@@ |\+[^+]|-[^-])")


def strip_artifacts(text: str, max_chars: int = 280) -> str:
    out: list[str] = []
    in_fence = False
    for line in (text or "").splitlines():
        if line.strip().startswith("```"):
            in_fence = not in_fence
            continue
        if in_fence or _DIFF_LINE.match(line):
            continue
        out.append(line.strip())
    s = " ".join(x for x in out if x)
    s = re.sub(r"\s+", " ", s).strip()
    if len(s) > max_chars:
        s = s[: max_chars - 1].rsplit(" ", 1)[0] + "…"
    return s


def _bullets(items: list[str], empty: str) -> str:
    items = [strip_artifacts(i) for i in items]
    items = [i for i in dict.fromkeys(items) if i]
    if not items:
        return f"- {empty}"
    return "\n".join(f"- {i}" for i in items)


class OfflineSynthesizer:
    """Deterministic rule-card writer. Zero LLM calls, zero cost."""

    name = "offline"

    def synthesize(self, ev: ClusterEvidence) -> RuleCard:
        scope = ", ".join(ev.keywords[:6]) or ev.title
        where = f" in {', '.join(ev.repos[:3])}" if ev.repos else ""
        description = f"Use when a task involves {scope}{where}."
        total = ev.n_pass + ev.n_fail + ev.n_unknown
        parts = [
            f"# {ev.title}",
            "",
            f"Evidence: {total} past runs ({ev.n_pass} accepted, {ev.n_fail} rejected"
            + (f", {ev.n_unknown} unclear" if ev.n_unknown else "")
            + "). Rules below are generalized from what the requester accepted versus rejected.",
            "",
            "## Do",
            _bullets(ev.pass_behaviors, "Read the request fully and match the requested scope and format before acting."),
            "",
            "## User rules and preferences",
            _bullets(ev.user_rules, "No explicit preference was stated; follow the request literally and keep changes minimal."),
        ]
        if ev.superseded:
            parts += ["", "## Superseded (older preference, do not follow)", _bullets(ev.superseded, "")]
        parts += [
            "",
            "## Avoid (seen in rejected runs)",
            _bullets(ev.fail_behaviors, "Do not claim success without checking the result against the request."),
            "",
            "## Checks before finishing",
            _bullets(ev.checks, "Re-read the request and confirm every constraint and preference is satisfied."),
        ]
        if ev.crystallized:
            parts += ["", "## Recurring patterns (FluctlightDB consolidation)", _bullets(ev.crystallized, "")]
        body = "\n".join(parts)
        if len(body) > MAX_CARD_CHARS:
            body = body[:MAX_CARD_CHARS]
        return RuleCard(ev.slug, ev.title, description, body, self.name)


# --------------------------------------------------------------------------
# OpenRouter / OpenAI-compatible client (Milestone 1)
# --------------------------------------------------------------------------

Transport = Callable[[str, dict[str, str], bytes, float], tuple[int, bytes]]


def _urllib_transport(url: str, headers: dict[str, str], body: bytes, timeout: float) -> tuple[int, bytes]:
    req = urllib.request.Request(url, data=body, headers=headers, method="POST")
    try:
        with urllib.request.urlopen(req, timeout=timeout) as resp:
            return resp.status, resp.read()
    except urllib.error.HTTPError as e:
        return e.code, e.read()


SYNTH_SYSTEM = (
    "You write durable procedural memory for a future coding agent. Given evidence from past "
    "agent runs (accepted vs rejected), write ONE skill card in Markdown. Start with a line "
    "'DESCRIPTION: Use when ...' then sections: ## Do, ## User rules and preferences, "
    "## Avoid (seen in rejected runs), ## Checks before finishing. Use imperative rules. "
    "Do not copy final answers, patches, diff hunks, or commands that reproduce a prior artifact. "
    "Keep it under 1500 words."
)


class OpenRouterSynthesizer:
    """OpenAI-compatible chat-completions synthesizer with ledger accounting."""

    name = "openrouter"

    def __init__(
        self,
        model: str,
        ledger: CostLedger,
        *,
        api_key: str | None = None,
        base_url: str | None = None,
        transport: Transport | None = None,
        timeout: float = 120.0,
        fallback: Synthesizer | None = None,
        max_tokens: int = 2000,
    ) -> None:
        self.model = model.split("/", 1)[1] if model.startswith("openrouter/") else model
        self.ledger = ledger
        self.api_key = api_key or os.environ.get("OPENROUTER_API_KEY") or os.environ.get("OPENAI_API_KEY")
        self.base_url = (base_url or os.environ.get("FLUCTLIGHT_FM_BASE_URL") or "https://openrouter.ai/api/v1").rstrip("/")
        self.transport = transport or _urllib_transport
        self.timeout = timeout
        self.fallback = fallback or OfflineSynthesizer()
        self.max_tokens = max_tokens
        if not self.api_key:
            raise ValueError("OpenRouterSynthesizer needs OPENROUTER_API_KEY (or OPENAI_API_KEY)")

    def _evidence_prompt(self, ev: ClusterEvidence) -> str:
        payload = {
            "family": ev.title,
            "keywords": ev.keywords,
            "repos": ev.repos,
            "counts": {"accepted": ev.n_pass, "rejected": ev.n_fail, "unclear": ev.n_unknown},
            "task_examples": [strip_artifacts(t, 400) for t in ev.task_examples[:5]],
            "accepted_run_behaviors": ev.pass_behaviors,
            "rejected_run_behaviors": ev.fail_behaviors,
            "user_rules": ev.user_rules,
            "superseded": ev.superseded,
            "crystallized": ev.crystallized,
        }
        return json.dumps(payload, ensure_ascii=False, indent=1)

    def complete(self, messages: list[dict[str, str]], purpose: str, max_tokens: int | None = None) -> str:
        body = json.dumps({
            "model": self.model,
            "messages": messages,
            "max_tokens": max_tokens or self.max_tokens,
            "temperature": 0.2,
            "usage": {"include": True},
        }).encode("utf-8")
        headers = {
            "Authorization": f"Bearer {self.api_key}",
            "Content-Type": "application/json",
            "X-Title": "FluctlightDB FrontierMemory",
        }
        status, raw = self.transport(f"{self.base_url}/chat/completions", headers, body, self.timeout)
        try:
            data: dict[str, Any] = json.loads(raw.decode("utf-8", errors="replace"))
        except json.JSONDecodeError:
            data = {}
        usage = data.get("usage") or {}
        pin = int(usage.get("prompt_tokens") or 0)
        pout = int(usage.get("completion_tokens") or 0)
        cached = int((usage.get("prompt_tokens_details") or {}).get("cached_tokens") or 0)
        if usage.get("cost") is not None:
            cost, src = float(usage["cost"]), "provider"
        else:
            cost, src = self.ledger.estimate_cost(self.model, pin, pout)
        ok = status == 200 and bool(data.get("choices"))
        self.ledger.record(CallRecord(purpose, self.model, pin, pout, cached, cost, src, ok,
                                      None if ok else f"HTTP {status}: {str(data.get('error') or raw[:200])}"))
        if not ok:
            raise RuntimeError(f"synthesis call failed: HTTP {status}")
        msg = data["choices"][0].get("message") or {}
        return str(msg.get("content") or "")

    def synthesize(self, ev: ClusterEvidence) -> RuleCard:
        try:
            text = self.complete(
                [{"role": "system", "content": SYNTH_SYSTEM}, {"role": "user", "content": self._evidence_prompt(ev)}],
                purpose=f"synthesize:{ev.cluster_id}",
            )
        except Exception:
            card = self.fallback.synthesize(ev)
            card.synthesizer = f"{self.fallback.name}-fallback"
            return card
        description = f"Use when a task involves {', '.join(ev.keywords[:6]) or ev.title}."
        lines = text.strip().splitlines()
        if lines and lines[0].upper().startswith("DESCRIPTION:"):
            description = lines[0].split(":", 1)[1].strip() or description
            lines = lines[1:]
        body = strip_card("\n".join(lines))
        if not body.strip():
            card = self.fallback.synthesize(ev)
            card.synthesizer = f"{self.fallback.name}-fallback"
            return card
        return RuleCard(ev.slug, ev.title, description, body[:MAX_CARD_CHARS], self.name)

    def classify_outcome(self, text: str) -> str:
        """Cheap-LLM fallback hook for ambiguous trailing user messages."""
        try:
            reply = self.complete(
                [
                    {"role": "system", "content": "Classify the user's reply about an agent's work. Answer with exactly one word: pass, fail, or unknown."},
                    {"role": "user", "content": text[:2000]},
                ],
                purpose="outcome-fallback",
                max_tokens=4,
            )
        except Exception:
            return "unknown"
        word = reply.strip().lower().strip(".")
        return word if word in ("pass", "fail") else "unknown"


def strip_card(text: str) -> str:
    """Remove diff hunks from a model-written card but keep normal markdown."""
    return "\n".join(l for l in text.splitlines() if not _DIFF_LINE.match(l))


def choose_synthesizer(offline: bool, model: str | None, ledger: CostLedger, **kw: Any) -> Synthesizer:
    """Offline when asked, or when no provider key is configured."""
    has_key = bool(os.environ.get("OPENROUTER_API_KEY") or os.environ.get("OPENAI_API_KEY"))
    if offline or not has_key or not model:
        ledger.mode = "offline"
        return OfflineSynthesizer()
    ledger.mode = "llm"
    return OpenRouterSynthesizer(model, ledger, **kw)

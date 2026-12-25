"""Pass-vs-fail contrastive diffing inside each task family (zero LLM cost).

Extracts abstracted behaviours, not artifacts:
* tool-use patterns more common in accepted than rejected runs (and vice versa)
* verification behaviour (ran tests / re-read files) vs none
* user corrections and preference statements, ordered in time; later statements
  on the same topic supersede earlier ones (checked against FluctlightDB's
  conflict lattice via ``resolve``)
"""

from __future__ import annotations

import re
from collections import Counter
from dataclasses import dataclass, field

from .cluster import keywords_for, repo_names, tokens
from .normalize import Trajectory
from .outcome import FAIL, PASS, UNKNOWN
from .synthesize import ClusterEvidence, strip_artifacts

VERIFY_TOOLS = re.compile(r"(test|pytest|check|lint|verify|diff|status)", re.I)
VERIFY_CMD = re.compile(r"\b(pytest|unittest|npm test|cargo test|go test|ruff|mypy|tsc|make test|jest|vitest)\b", re.I)

PREF_CUE = re.compile(
    r"\b(prefer|always|never|don'?t|do not|please|keep|use|avoid|make sure|from now on|instead|should|no longer|actually|rather|only|without|must)\b",
    re.I,
)


@dataclass
class Item:
    traj: Trajectory
    outcome: str
    order: int


@dataclass
class Family:
    cluster_id: str
    items: list[Item] = field(default_factory=list)


def _tool_set(t: Trajectory) -> set[str]:
    return {c.tool_name.lower() for c in t.tool_calls() if c.tool_name}


def _verified(t: Trajectory) -> bool:
    for c in t.tool_calls():
        if c.tool_name and VERIFY_TOOLS.search(c.tool_name):
            return True
        if c.tool_args and VERIFY_CMD.search(c.tool_args):
            return True
    return False


def _rate(items: list[Item], pred) -> float:
    return (sum(1 for i in items if pred(i.traj)) / len(items)) if items else 0.0


def _sentences(text: str) -> list[str]:
    return [s.strip() for s in re.split(r"(?<=[.!?])\s+|\n+", text or "") if s.strip()]


def preference_statements(t: Trajectory) -> list[str]:
    """User sentences that state a preference, constraint or correction (excluding the task itself)."""
    users = t.user_turns()
    out: list[str] = []
    for u in users[1:]:
        for s in _sentences(u.text):
            if PREF_CUE.search(s) and 8 <= len(s) <= 400:
                out.append(s)
    return out


def _topic(sentence: str) -> set[str]:
    return set(tokens(sentence))


def _negated(sentence: str) -> bool:
    return bool(re.search(r"\b(don'?t|do not|never|no longer|stop|avoid|not)\b", sentence, re.I))


def resolve_preferences(statements: list[tuple[int, str]]) -> tuple[list[str], list[str]]:
    """Return (current rules, superseded rules). Later statements win on the same topic when polarity flips."""
    statements = sorted(statements, key=lambda x: x[0])
    current: list[tuple[int, str]] = []
    superseded: list[str] = []
    for order, s in statements:
        st = _topic(s)
        replaced = []
        for prev in current:
            pt = _topic(prev[1])
            if not st or not pt:
                continue
            overlap = len(st & pt) / max(1, min(len(st), len(pt)))
            if overlap >= 0.5 and (_negated(prev[1]) != _negated(s) or _changes(prev[1], s)):
                replaced.append(prev)
        for prev in replaced:
            current.remove(prev)
            superseded.append(prev[1])
        if not any(_topic(c[1]) == st and c[1].lower() == s.lower() for c in current):
            current.append((order, s))
    return [s for _, s in current], list(dict.fromkeys(superseded))


def _changes(a: str, b: str) -> bool:
    return bool(re.search(r"\b(instead|actually|now|from now on|changed?|rather|no longer)\b", b, re.I)) and a.lower() != b.lower()


def build_evidence(fam: Family, store=None, background: list[list[str]] | None = None) -> ClusterEvidence:
    items = fam.items
    passes = [i for i in items if i.outcome == PASS]
    fails = [i for i in items if i.outcome == FAIL]
    unknown = [i for i in items if i.outcome == UNKNOWN]
    texts = [i.traj.task for i in items]
    kws = keywords_for(texts, background or [tokens(t) for t in texts])
    repos = list(dict.fromkeys(r for i in items for r in repo_names(i.traj)))

    pass_b: list[str] = []
    fail_b: list[str] = []

    # Tool patterns.
    ptools = Counter(t for i in passes for t in _tool_set(i.traj))
    ftools = Counter(t for i in fails for t in _tool_set(i.traj))
    for tool in sorted(set(ptools) | set(ftools)):
        pr = ptools[tool] / len(passes) if passes else 0.0
        fr = ftools[tool] / len(fails) if fails else 0.0
        if passes and pr >= 0.5 and pr - fr >= 0.25:
            pass_b.append(f"Use the `{tool}` step: it appears in {ptools[tool]}/{len(passes)} accepted runs versus {ftools[tool]}/{len(fails) or 0} rejected runs.")
        elif fails and fr >= 0.5 and fr - pr >= 0.25:
            fail_b.append(f"Relying on `{tool}` alone: it appears in {ftools[tool]}/{len(fails)} rejected runs versus {ptools[tool]}/{len(passes) or 0} accepted runs.")

    # Verification behaviour.
    pv, fv = _rate(passes, _verified), _rate(fails, _verified)
    checks: list[str] = []
    if passes and pv >= 0.5:
        pass_b.append("Verify the change before reporting done (run the relevant tests or checks and read the output).")
        checks.append("Run the project's tests or checks and confirm they pass.")
    if fails and fv < pv:
        fail_b.append("Reporting completion without verifying the result.")
    if passes and not fails:
        checks.append("Compare the result with each constraint the requester stated.")

    # Scope: rejected runs that did more than asked (many tool calls) vs accepted.
    if passes and fails:
        pcalls = sum(len(i.traj.tool_calls()) for i in passes) / len(passes)
        fcalls = sum(len(i.traj.tool_calls()) for i in fails) / len(fails)
        if fcalls > 2 * max(1.0, pcalls):
            fail_b.append("Doing far more than the request asked for; keep the change scoped.")
        if pcalls > 2 * max(1.0, fcalls):
            pass_b.append("Inspect the relevant files and context before changing anything.")

    # User corrections in rejected runs describe what went wrong.
    for i in fails:
        for s in preference_statements(i.traj)[:3]:
            fail_b.append("Rejected because: " + strip_artifacts(s, 220))
        tail = i.traj.trailing_user
        if tail and not preference_statements(i.traj):
            fail_b.append("Rejected because: " + strip_artifacts(tail, 220))

    # Preferences over time.
    stmts: list[tuple[int, str]] = []
    for i in items:
        for s in preference_statements(i.traj):
            stmts.append((i.order, strip_artifacts(s, 240)))
    # Accepted outcomes that restate a preference.
    current, superseded = resolve_preferences(stmts)
    user_rules = [f"Follow the requester's stated rule: {s}" for s in current[:10]]

    crystallized: list[str] = []
    if store is not None:
        cue = " ".join(kws) or (texts[0][:200] if texts else fam.cluster_id)
        for fact in store.cortex(cue, limit=8):
            if isinstance(fact, (list, tuple)) and fact:
                term, conf = fact[0], (fact[1] if len(fact) > 1 else None)
                if str(term).lower() not in {"task", "tools", "outcome", "final"}:
                    crystallized.append(f"Cortex associates '{term}' with this family" + (f" (confidence {float(conf):.2f})" if conf is not None else "") + ".")
            elif isinstance(fact, dict):
                crystallized.append(strip_artifacts(str(fact.get("content") or fact), 200))
        hits = store.recall(cue, limit=6)
        pc = sum(1 for h in hits if "outcome (pass)" in str(h.get("content", "")))
        fc = sum(1 for h in hits if "outcome (fail)" in str(h.get("content", "")))
        if hits:
            crystallized.append(f"Hybrid recall for this family returned {len(hits)} traces ({pc} accepted, {fc} rejected).")
        if current:
            res = store.resolve(current[-1][:200])
            if res.get("contested"):
                crystallized.append("Conflict lattice marks the latest preference as contested; prefer the most recent requester statement.")

    title = " / ".join(kws[:3]) if kws else fam.cluster_id
    slug = re.sub(r"[^a-z0-9]+", "-", "-".join(kws[:3]).lower()).strip("-") or fam.cluster_id
    return ClusterEvidence(
        cluster_id=fam.cluster_id,
        slug=f"{fam.cluster_id}-{slug}"[:60].strip("-"),
        title=title,
        keywords=kws,
        n_pass=len(passes),
        n_fail=len(fails),
        n_unknown=len(unknown),
        repos=repos,
        task_examples=[strip_artifacts(t, 300) for t in texts[:5]],
        pass_behaviors=pass_b[:8],
        fail_behaviors=list(dict.fromkeys(fail_b))[:8],
        user_rules=user_rules,
        superseded=[f"Older preference: {s}" for s in superseded[:5]],
        checks=checks or ["Re-read the request and confirm every constraint and stated preference is satisfied."],
        crystallized=crystallized[:6],
        formats=sorted({i.traj.fmt for i in items}),
    )

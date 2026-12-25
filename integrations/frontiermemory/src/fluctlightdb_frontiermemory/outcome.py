"""Rule-based outcome classifier for the trailing natural-language user message.

The corpus has no PASS/FAIL marker: each file ends with a user reply saying, in
natural language, whether the work was right, worked, or is still wrong. This
module scores that reply with weighted phrase rules. Ambiguous replies return
``unknown`` and can optionally be sent to a cheap-LLM fallback hook.
"""

from __future__ import annotations

import re
from dataclasses import dataclass
from typing import Callable, Iterable

PASS = "pass"
FAIL = "fail"
UNKNOWN = "unknown"

# (regex, weight). Patterns are matched on lower-cased text.
FAIL_PATTERNS: list[tuple[str, float]] = [
    (r"\bstill (?:wrong|broken|failing|fails|incorrect|not|off|missing|seeing|getting|an? (?:error|issue|problem)|the same)", 3.0),
    (r"\b(?:doesn'?t|does not|didn'?t|did not|won'?t|will not|isn'?t|is not|aren'?t|are not|not) (?:quite |really |actually )?(?:work|working|right|correct|fixed|pass|passing|match|what i)", 3.0),
    (r"\b(?:incorrect|wrong|broken|buggy)\b", 2.0),
    (r"\b(?:failed|fails|failing|failure)\b", 2.0),
    (r"\bnot (?:quite |exactly )?what i (?:asked|wanted|meant|expected)", 3.0),
    (r"\b(?:that'?s|this is|it'?s) not (?:it|right|correct|what)", 3.0),
    (r"\b(?:try again|please fix|fix (?:it|this)|redo|revert)", 1.5),
    (r"\b(?:missing|missed) (?:the|some|a|my)", 1.5),
    (r"\b(?:error|errors|crash|crashes|exception|traceback)\b.*\b(?:still|again|now)\b", 1.5),
    (r"\bno,? (?:that|this|it)(?:'s| is)? (?:not|wrong)", 3.0),
    (r"\b(?:worse|regress(?:ed|ion))\b", 2.0),
    (r"\b(?:you|it) (?:ignored|skipped|forgot|missed)\b", 2.0),
    (r"\b(?:unfortunately|sadly)\b", 1.0),
    (r"^\s*(?:no|nope)\b", 1.5),
    (r"\btoo (?:long|short|verbose|detailed|brief|slow|noisy|shouty|much|many)\b", 1.5),
    (r"\b(?:please )?(?:keep|make) it (?:to )?(?:a few|short|shorter|brief|concise)", 0.6),
]

PASS_PATTERNS: list[tuple[str, float]] = [
    (r"\b(?:that'?s|this is|it'?s|looks|seems) (?:exactly |all |now )?(?:right|correct|perfect|great|good|what i (?:wanted|asked|needed))", 3.0),
    (r"\b(?:it|that|this|everything|all) (?:works|worked)(?: now| perfectly| great| fine)?\b", 3.0),
    (r"\bworks (?:now|perfectly|great|fine|for me)\b", 2.5),
    (r"\b(?:perfect|exactly what i|spot on|lgtm|looks good|great,? thanks|thanks,? (?:that|this) (?:works|is))\b", 2.0),
    (r"\b(?:fixed|resolved|solved)\b(?! (?:yet|\?))", 1.5),
    (r"\b(?:correct|right) (?:now|answer|result|output)", 2.0),
    (r"\b(?:all|tests?) (?:pass|passes|passed|passing|green)\b", 2.5),
    (r"\b(?:thank you|thanks)\b", 0.8),
    (r"\b(?:approved|ship it|merge it|good to go)\b", 2.0),
    (r"^\s*(?:yes|yep|yeah|ok(?:ay)?|great|nice|awesome)\b", 0.8),
    (r"\b(?:confirmed|verified)\b", 1.5),
    (r"\bthat format works\b", 2.0),
]

# Phrases that flip meaning: "not wrong" is not a failure.
NEGATED_FAIL = re.compile(r"\b(?:not|no longer|isn'?t|wasn'?t|nothing) (?:wrong|broken|incorrect|failing)\b")

_FAIL = [(re.compile(p), w) for p, w in FAIL_PATTERNS]
_PASS = [(re.compile(p), w) for p, w in PASS_PATTERNS]

FallbackHook = Callable[[str], str]


@dataclass
class Outcome:
    label: str
    confidence: float
    pass_score: float
    fail_score: float
    method: str  # rules | fallback | none
    evidence: str = ""


def score_text(text: str) -> tuple[float, float]:
    t = " ".join((text or "").lower().split())
    if not t:
        return 0.0, 0.0
    fail = sum(w for rx, w in _FAIL if rx.search(t))
    ok = sum(w for rx, w in _PASS if rx.search(t))
    if NEGATED_FAIL.search(t):
        fail = max(0.0, fail - 2.0)
        ok += 1.0
    return ok, fail


def classify(text: str, fallback: FallbackHook | None = None) -> Outcome:
    ok, fail = score_text(text)
    margin = abs(ok - fail)
    if ok == 0 and fail == 0:
        label, conf = UNKNOWN, 0.0
    elif fail > ok and (fail >= 1.5 or margin >= 1.0):
        label, conf = FAIL, min(1.0, 0.5 + margin / 6)
    elif ok > fail and (ok >= 1.5 or margin >= 0.8):
        label, conf = PASS, min(1.0, 0.5 + margin / 6)
    else:
        label, conf = UNKNOWN, 0.3
    if label == UNKNOWN and fallback is not None and (text or "").strip():
        try:
            got = (fallback(text) or "").strip().lower()
        except Exception:
            got = ""
        if got in (PASS, FAIL):
            return Outcome(got, 0.6, ok, fail, "fallback", text[:300])
    return Outcome(label, conf, ok, fail, "rules" if text.strip() else "none", text[:300])


def classify_all(texts: Iterable[str], fallback: FallbackHook | None = None) -> list[Outcome]:
    return [classify(t, fallback) for t in texts]

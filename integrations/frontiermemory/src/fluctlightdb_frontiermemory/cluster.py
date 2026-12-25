"""Local task-family clustering: FluctlightDB Rust embeddings + BM25, no LLM."""

from __future__ import annotations

import math
import os
import re
from collections import Counter
from pathlib import Path

from .normalize import Trajectory

STOP = set("""a an the and or but if then else of to in on at for from by with without into over under is are was were be been being
it its this that these those i me my we our you your he she they them their as so do does did done can could should would will
just please thanks thank hi hey hello ok okay now also very really there here what which who whom whose when where why how all any
some no not only own same than too s t don should now up out about after before again further once more most other such use using
used make made get got let lets want need like file files code""".split())

_TOKEN = re.compile(r"[a-zA-Z][a-zA-Z0-9_\-]{2,}")
_REPO = re.compile(r"github\.com/([\w.\-]+/[\w.\-]+)")


def tokens(text: str) -> list[str]:
    return [t.lower() for t in _TOKEN.findall(text or "") if t.lower() not in STOP]


def repo_names(traj: Trajectory) -> list[str]:
    names: list[str] = []
    blob = " ".join([traj.task] + [t.text for t in traj.turns[:6]])
    for m in _REPO.findall(blob):
        names.append(m.rstrip(".git").lower())
    if traj.cwd:
        base = Path(traj.cwd.rstrip("/")).name
        if base and base not in ("workspace", "app", "home", "root", "tmp"):
            names.append(base.lower())
    return list(dict.fromkeys(names))


def cluster_text(traj: Trajectory) -> str:
    repos = " ".join(repo_names(traj))
    followups = " ".join(u.text for u in traj.user_turns()[1:-1])[:1500]
    return f"{traj.task[:3000]} {followups} {repos} {repos}".strip()


class BM25:
    def __init__(self, docs: list[list[str]], k1: float = 1.5, b: float = 0.75) -> None:
        self.k1, self.b = k1, b
        self.docs = [Counter(d) for d in docs]
        self.lens = [sum(c.values()) for c in self.docs]
        self.avg = (sum(self.lens) / len(self.lens)) if self.lens else 0.0
        df: Counter = Counter()
        for c in self.docs:
            df.update(c.keys())
        n = len(docs)
        self.idf = {t: math.log(1 + (n - d + 0.5) / (d + 0.5)) for t, d in df.items()}

    def score(self, query: list[str], i: int) -> float:
        doc = self.docs[i]
        dl = self.lens[i] or 1
        s = 0.0
        for q in query:
            f = doc.get(q, 0)
            if f:
                s += self.idf.get(q, 0.0) * f * (self.k1 + 1) / (f + self.k1 * (1 - self.b + self.b * dl / (self.avg or 1)))
        return s


def cosine(a: list[float], b: list[float]) -> float:
    num = sum(x * y for x, y in zip(a, b))
    da = math.sqrt(sum(x * x for x in a)) or 1.0
    db = math.sqrt(sum(y * y for y in b)) or 1.0
    return num / (da * db)


def load_embedder(model_dir: str | None = None, model: str = "potion-base-8M"):
    """Load FluctlightDB's pure-Rust BuiltinEmbedder from a local model dir (no download)."""
    from fluctlightdb.embed import BuiltinEmbedder

    candidates = [model_dir, os.environ.get("FLUCTLIGHT_FM_MODEL_DIR")]
    cache = Path(os.environ.get("FLUCTLIGHT_MODEL_DIR") or Path.home() / ".cache" / "fluctlightdb" / "models") / model
    candidates.append(str(cache))
    candidates.append(f"/tmp/fl-embed-models/{model}")
    for c in candidates:
        if c and (Path(c) / "model.safetensors").is_file():
            return BuiltinEmbedder(model, model_dir=c, download=False), str(c)
    try:
        return BuiltinEmbedder(model, download=False), "cache"
    except Exception:
        return BuiltinEmbedder(model, tier="lexical", download=False), "lexical"


def similarity_matrix(texts: list[str], vectors: list[list[float]], alpha: float = 0.7) -> list[list[float]]:
    toks = [tokens(t) for t in texts]
    bm = BM25(toks)
    n = len(texts)
    raw = [[0.0] * n for _ in range(n)]
    mx = 0.0
    for i in range(n):
        for j in range(i + 1, n):
            s = (bm.score(toks[i], j) + bm.score(toks[j], i)) / 2
            raw[i][j] = raw[j][i] = s
            mx = max(mx, s)
    sim = [[1.0] * n for _ in range(n)]
    for i in range(n):
        for j in range(i + 1, n):
            c = cosine(vectors[i], vectors[j]) if vectors else 0.0
            b = raw[i][j] / mx if mx else 0.0
            v = alpha * c + (1 - alpha) * b if vectors else b
            sim[i][j] = sim[j][i] = v
    return sim


def agglomerative(sim: list[list[float]], threshold: float) -> list[int]:
    """Average-linkage agglomerative clustering; deterministic tie-breaking by index."""
    n = len(sim)
    clusters: dict[int, list[int]] = {i: [i] for i in range(n)}
    while len(clusters) > 1:
        best = None
        keys = sorted(clusters)
        for ai, a in enumerate(keys):
            for b in keys[ai + 1:]:
                s = sum(sim[i][j] for i in clusters[a] for j in clusters[b]) / (len(clusters[a]) * len(clusters[b]))
                if best is None or s > best[0] + 1e-12:
                    best = (s, a, b)
        if best is None or best[0] < threshold:
            break
        _, a, b = best
        clusters[a] = clusters[a] + clusters[b]
        del clusters[b]
    labels = [0] * n
    ordered = sorted(clusters.values(), key=lambda m: min(m))
    for cid, members in enumerate(ordered):
        for m in members:
            labels[m] = cid
    return labels


def keywords_for(texts: list[str], background: list[list[str]], k: int = 6) -> list[str]:
    tf: Counter = Counter()
    for t in texts:
        tf.update(set(tokens(t)))
    bg: Counter = Counter()
    for d in background:
        bg.update(set(d))
    n = max(1, len(background))
    scored = []
    for term, c in tf.items():
        idf = math.log(1 + n / (1 + bg.get(term, 0)))
        scored.append((c * idf + 0.01 * len(term), term))
    scored.sort(key=lambda x: (-x[0], x[1]))
    return [t for _, t in scored[:k]]

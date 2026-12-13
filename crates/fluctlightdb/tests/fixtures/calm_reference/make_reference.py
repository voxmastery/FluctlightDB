"""Reference CALM scores for `calm_reference.json` (pinned by `calm::tests::reference_fixture_*`).

The scoring below is the offline reference implementation of CALM, transcribed without
changes: `toks` and the BM25 weights (`bmW`/`bmq`) as the reference computed its lexical
lane, the speaker indicator as it matched speaker names (`re.search(r"\\b" + name + r"\\b")`
on the lower-cased cue), session neighbours, and `S()` with the shipped weights
(m in {cos, dot}, wl=2, tau=8, spk=0.5, a=0.3). The stemmer and stopwords are the frozen M1
normaliser, imported from `benchmarks/paraphrase/lexnorm.py`.

The fixture is eight turns in two sessions with 6-d vectors of different lengths (so cosine
and dot rank differently) and cues that exercise every lane: lexical plus a named speaker,
only stopwords, a speaker named in another case and followed by an apostrophe, a non-ASCII
letter, no lexical match at all. Ties within 1e-4 are rejected so the Rust test can compare
rankings exactly.

Run from the repository root:  python crates/fluctlightdb/tests/fixtures/calm_reference/make_reference.py
"""
import json
import re
import sys
from pathlib import Path

import numpy as np

ROOT = Path(__file__).resolve().parents[5]
sys.path.insert(0, str(ROOT / "benchmarks" / "paraphrase"))
from lexnorm import STOPWORDS, stem  # noqa: E402

TURNS = [
    (1, "Caroline", "I went to a LGBTQ support group yesterday and it was so powerful."),
    (1, "Melanie", "Wow, that's cool! What happened at the support group?"),
    (1, "Caroline", "The transgender stories were inspiring. I'm thinking about counseling as a career."),
    (1, "Melanie", "Painting is my therapy; I painted a sunrise over the lake last week."),
    (2, "Caroline", "Researching adoption agencies, it's a big step for a single parent."),
    (2, "Melanie", "My kids loved the camping trip to the mountains, we roasted marshmallows."),
    (2, "Caroline", "Café pottery class was fun, I made a bowl!"),
    (2, "Melanie", "The pottery workshop is next Friday."),
]

CUES = [
    "What did Caroline say about the support group?",
    "Is it what it is?",
    "when is MELANIE's pottery workshop",
    "café adoption",
    "zebra quantum",
]


def toks(s):
    return [stem(t) for t in re.findall(r"[a-z0-9]+", s.lower().replace("'", "")) if len(t) > 1 and t not in STOPWORDS]


def bmW(docs, k1=1.2, b=0.75):
    vocab = {}
    for d in docs:
        for w in d:
            vocab.setdefault(w, len(vocab))
    n = len(docs)
    T = np.zeros((n, len(vocab)), np.float32)
    for i, d in enumerate(docs):
        for w in d:
            T[i, vocab[w]] += 1
    df = (T > 0).sum(0)
    idf = np.log(1 + (n - df + .5) / (df + .5))
    L = T.sum(1)
    avg = L.mean()
    W = idf * T * (k1 + 1) / (T + k1 * (1 - b + b * L / avg)[:, None])
    return vocab, W


def bmq(V, W, q):
    ix = [V[w] for w in set(toks(q)) if w in V]
    return W[:, ix].sum(1) if ix else np.zeros(W.shape[0], np.float32)


def zs(s):
    sd = s.std()
    return (s - s.mean()) / (sd if sd > 1e-9 else 1)


def S(k, P, prev, nxt):
    d = k[P.get("m", "cos")].copy()
    s = zs(d)
    bm = k["bm"]
    if P.get("wl") and bm.max() > 0:
        gate = min(1.0, bm.max() / P["tau"]) if P.get("tau") else 1.0
        s = s + P["wl"] * gate * bm / bm.max()
    if P.get("spk"):
        s = s + P["spk"] * k["spk"]
    if P.get("a"):
        idx = np.arange(len(s))
        s = s + P["a"] * np.maximum(np.where(prev != idx, s[prev], -1e9), np.where(nxt != idx, s[nxt], -1e9)).clip(min=s.min())
    return s


def main():
    rng = np.random.default_rng(20261213)
    n = len(TURNS)
    E = rng.normal(size=(n, 6)).astype(np.float32) * rng.uniform(0.5, 3.0, size=(n, 1)).astype(np.float32)
    Q = rng.normal(size=(len(CUES), 6)).astype(np.float32) * np.float32(1.7)
    texts = [f"{spk}: {t}" for _, spk, t in TURNS]
    sess = np.array([s for s, _, _ in TURNS])
    spk = np.array([sp for _, sp, _ in TURNS])
    speakers = sorted(set(spk))
    prev = np.array([i - 1 if i > 0 and sess[i - 1] == sess[i] else i for i in range(n)])
    nxt = np.array([i + 1 if i + 1 < n and sess[i + 1] == sess[i] else i for i in range(n)])
    V, W = bmW([toks(t) for t in texts])
    En = E / np.linalg.norm(E, axis=1)[:, None]
    out = {"turns": [], "cues": []}
    for i, (s, sp, t) in enumerate(TURNS):
        out["turns"].append({"context": f"session_{s}", "content": texts[i], "vector": [float(x) for x in E[i]]})
    for qi, q in enumerate(CUES):
        v = Q[qi]
        ql = q.lower()
        sv = np.zeros(n, np.float32)
        for name in speakers:
            if re.search(r"\b" + re.escape(name.lower()) + r"\b", ql):
                sv[spk == name] = 1
        k = {"cos": En @ (v / np.linalg.norm(v)), "dot": E @ v, "bm": bmq(V, W, q), "spk": sv}
        entry = {"cue": q, "vector": [float(x) for x in v], "bm25": [float(x) for x in k["bm"]], "speaker_named": [bool(x) for x in sv]}
        for m in ("cos", "dot"):
            sc = S(k, dict(m=m, wl=2, tau=8, spk=0.5, a=0.3), prev, nxt)
            order = np.argsort(-sc, kind="stable")
            gaps = np.diff(np.sort(sc))
            assert gaps.min() > 1e-4, (q, m, gaps.min())
            entry[m] = {"scores": [float(x) for x in sc], "ranking": [int(x) for x in order]}
        out["cues"].append(entry)
    dst = Path(__file__).with_name("calm_reference.json")
    dst.write_text(json.dumps(out, indent=1) + "\n")
    print("wrote", dst)


if __name__ == "__main__":
    main()

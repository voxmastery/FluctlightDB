"""Evidence recall through the default ``activate(cue, limit=k)`` path (milestone M2).

``benchmarks/recall_latency_bench.py`` times ``activate(cue, limit=8)`` on stores
built with plain ``experience(turn)`` (no embeddings, default embedded config).
The frozen LoCoMo numbers (72.6% @5 / 96.8% @150) come from a different path
(``locomo_engine_maxsim.py``: MiniLM token vectors + ``chorus_recall_maxsim``), so
they say nothing about whether a change to the default recall path kept its
accuracy. This harness scores that default path directly.

Store construction is the latency harness's: ``connect_embedded(path)`` and one
``experience(text)`` per turn, text = ``"speaker: text"`` (LoCoMo) or
``"role: content"`` (LongMemEval-S), no context / doc ids / vectors. Results are
mapped back to their source turn by exact content match (content -> set of dia_ids
or session ids); content shared by several turns maps to all of them, and the
number of such ambiguous results is reported.

LoCoMo (``--dataset locomo``)
  One store per conversation (as ``locomo_engine_maxsim.py`` / ``locomo_honest.py``
  do), questions with evidence only, evidence parsed with
  ``locomo_eval.normalize_evidence``. recall@k = mean over questions of the
  fraction of gold dia_ids among the top-k results' dia_ids (raw, no neighbour
  expansion) -- the same convention as the frozen numbers, so they can be read
  side by side, but the retrieval path differs.
  Two fresh stores per conversation, so recall side effects of one pass cannot
  leak into the other:
    pass "limit8":   activate(q, limit=8)   -> recall@1, @5, @8
    pass "limit150": activate(q, limit=150) -> recall@5, @10, @20, @50, @150
  If activate returns fewer than k results, recall@k uses what came back; the
  maximum number of results returned is reported.

LongMemEval-S (``--dataset lme``)
  One store per question with that question's haystack sessions (file order),
  first ``--lme-n`` questions in file order (a deterministic SUBSET, labelled as
  such), abstention questions (question_id ending ``_abs``) skipped as in the
  official retrieval metric. activate(question, limit=8); hit if any
  answer_session_id is among the top-8 results' source sessions (recall_any@8,
  the ``longmemeval_bench.session_in_recalls`` convention).

Usage:
  python benchmarks/activate_accuracy_bench.py --dataset locomo --label after@9f3901f0 \
      --json-out /tmp/acc_locomo_after.json --per-q-out /tmp/acc_locomo_after_perq.json
  python benchmarks/activate_accuracy_bench.py --dataset lme --lme-n 40 ...
"""
from __future__ import annotations

import argparse
import hashlib
import json
import os
import platform
import shutil
import sys
import time
from importlib import metadata
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
from recall_latency_bench import find_data, git_rev, loadavg, sha256  # noqa: E402

LOCOMO_PASSES = {"limit8": (8, [1, 5, 8]), "limit150": (150, [5, 10, 20, 50, 150])}


def normalize_evidence(evidence: list) -> list[str]:
    # Same rule as benchmarks/locomo_eval.normalize_evidence (inlined so this harness
    # does not import the embedding stack that module pulls in).
    out: list[str] = []
    for raw in evidence:
        for tok in str(raw).replace(";", " ").split():
            tok = tok.strip()
            if tok.startswith("D") and ":" in tok:
                out.append(tok)
    return out


def remove_store(store: Path) -> None:
    shutil.rmtree(store, ignore_errors=True)
    for f in store.parent.glob(store.name + ".*"):
        f.unlink(missing_ok=True)


def chash(s: str) -> str:
    return hashlib.sha1(s.encode()).hexdigest()[:12]


def build_store(path: Path, turns: list[tuple[str, str]]):
    """turns: (text, source_id). Returns (brain, content -> set(source ids), write seconds)."""
    from fluctlightdb import connect_embedded

    remove_store(path)
    path.parent.mkdir(parents=True, exist_ok=True)
    b = connect_embedded(str(path))
    src: dict[str, set[str]] = {}
    t0 = time.perf_counter()
    for text, sid in turns:
        b.experience(text)
        src.setdefault(text, set()).add(sid)
    return b, src, time.perf_counter() - t0


def map_results(recalls: list[dict], src: dict[str, set[str]]):
    ranked, unmapped, ambiguous = [], 0, 0
    for r in recalls:
        content = (r.get("episode") or {}).get("content") or ""
        ids = src.get(content)
        if ids is None:
            unmapped += 1
            ids = set()
        elif len(ids) > 1:
            ambiguous += 1
        ranked.append({"ids": sorted(ids), "h": chash(content)})
    return ranked, unmapped, ambiguous


def locomo_conversations(path: Path):
    import re

    data = json.loads(path.read_text())
    if isinstance(data, dict):
        data = list(data.values())
    for ci, item in enumerate(data):
        conv = item.get("conversation") or {}
        sess = sorted(
            (k for k in conv if re.fullmatch(r"session_\d+", k) and isinstance(conv[k], list)),
            key=lambda k: int(k.split("_")[1]),
        )
        turns = []
        for k in sess:
            for t in conv[k]:
                if not isinstance(t, dict):
                    continue
                text = (t.get("text") or "").strip()
                if text:  # same filter and text format as recall_latency_bench.py
                    turns.append((f"{t.get('speaker') or 'user'}: {text}", str(t.get("dia_id") or "").strip()))
        qas = []
        for qa in item.get("qa") or []:
            q = (qa.get("question") or "").strip() if isinstance(qa, dict) else ""
            ev = normalize_evidence(qa.get("evidence") or []) if q else []
            if q and ev:
                qas.append({"q": q, "ev": ev, "cat": qa.get("category")})
        yield ci, turns, qas


def run_locomo(path: Path, args) -> tuple[dict, list]:
    per_q: list[dict] = []
    agg = {p: {k: 0.0 for k in ks} for p, (_, ks) in LOCOMO_PASSES.items()}
    max_ret = {p: 0 for p in LOCOMO_PASSES}
    min_ret = {p: 10**9 for p in LOCOMO_PASSES}
    unmapped = {p: 0 for p in LOCOMO_PASSES}
    ambiguous = {p: 0 for p in LOCOMO_PASSES}
    write_s = 0.0
    nq = 0
    for ci, turns, qas in locomo_conversations(path):
        rows = [{"conv": ci, "q": qa["q"], "ev": qa["ev"], "cat": qa["cat"]} for qa in qas]
        for pname, (limit, ks) in LOCOMO_PASSES.items():
            store = Path(args.store_root) / f"locomo_c{ci}_{pname}_{os.getpid()}"
            b, src, ws = build_store(store, turns)
            write_s += ws
            for row, qa in zip(rows, qas):
                out = b.activate(qa["q"], limit=limit)
                ranked, um, am = map_results(out.get("recalls") or [], src)
                unmapped[pname] += um
                ambiguous[pname] += am
                max_ret[pname] = max(max_ret[pname], len(ranked))
                min_ret[pname] = min(min_ret[pname], len(ranked))
                ev = qa["ev"]
                rec = {}
                for k in ks:
                    got = {i for r in ranked[:k] for i in r["ids"]}
                    frac = sum(1 for e in ev if e in got) / len(ev)
                    rec[str(k)] = round(frac, 4)
                    agg[pname][k] += frac
                row[pname] = {"n": len(ranked), "recall": rec, "top": [r["h"] for r in ranked],
                              "top_ids": [r["ids"] for r in ranked[:8]]}
            del b
            if not args.keep_store:
                remove_store(store)
        nq += len(qas)
        per_q.extend(rows)
        print(f"[locomo] conv {ci} done, {nq} questions, {time.strftime('%H:%M:%S')}", flush=True)
    res = {
        "store_mode": "one store per conversation (10 stores per pass), fresh store per pass",
        "questions": nq,
        "write_s_total": round(write_s, 1),
        "passes": {
            p: {
                "limit": LOCOMO_PASSES[p][0],
                "recall_at_k_pct": {str(k): round(v / nq * 100, 2) for k, v in agg[p].items()},
                "results_returned_max": max_ret[p],
                "results_returned_min": min_ret[p],
                "unmapped_results": unmapped[p],
                "ambiguous_content_results": ambiguous[p],
            }
            for p in LOCOMO_PASSES
        },
    }
    return res, per_q


def run_lme(path: Path, args) -> tuple[dict, list]:
    data = json.loads(path.read_text())
    subset = data[: args.lme_n]
    per_q: list[dict] = []
    hits = n = skipped_abs = unmapped = ambiguous = ambiguous_only_hits = 0
    write_s = 0.0
    for qi, item in enumerate(subset):
        qid = str(item.get("question_id"))
        if qid.endswith("_abs"):
            skipped_abs += 1
            continue
        turns = []
        for sid, sess in zip(item.get("haystack_session_ids") or [], item.get("haystack_sessions") or []):
            for t in sess:
                text = (t.get("content") or "").strip()
                if text:  # same text format as recall_latency_bench.py
                    turns.append((f"{t.get('role') or 'user'}: {text}", str(sid)))
        store = Path(args.store_root) / f"lme_q{qi}_{os.getpid()}"
        b, src, ws = build_store(store, turns)
        write_s += ws
        q = (item.get("question") or "").strip()
        out = b.activate(q, limit=8)
        ranked, um, am = map_results(out.get("recalls") or [], src)
        unmapped += um
        ambiguous += am
        gold = {str(x) for x in item.get("answer_session_ids") or []}
        hit = any(g in r["ids"] for r in ranked[:8] for g in gold)
        strict = any(g in r["ids"] for r in ranked[:8] for g in gold if len(r["ids"]) == 1)
        if hit and not strict:
            ambiguous_only_hits += 1
        hits += hit
        n += 1
        per_q.append({"qi": qi, "question_id": qid, "type": item.get("question_type"), "q": q,
                      "turns": len(turns), "write_s": round(ws, 1), "hit": hit, "n": len(ranked),
                      "top": [r["h"] for r in ranked], "top_sessions": [r["ids"] for r in ranked]})
        del b
        if not args.keep_store:
            remove_store(store)
        print(f"[lme] q{qi} turns={len(turns)} write={ws:.1f}s hit={hit} ({hits}/{n}) {time.strftime('%H:%M:%S')}",
              flush=True)
    res = {
        "store_mode": "one store per question (its haystack sessions)",
        "subset": f"first {args.lme_n} questions in file order (NOT the full 500)",
        "lme_n_requested": args.lme_n,
        "questions_scored": n,
        "abstention_skipped": skipped_abs,
        "limit": 8,
        "recall_any_at_8_pct": round(hits / n * 100, 2) if n else None,
        "hits": f"{hits}/{n}",
        "hits_only_via_ambiguous_content": ambiguous_only_hits,
        "unmapped_results": unmapped,
        "ambiguous_content_results": ambiguous,
        "write_s_total": round(write_s, 1),
    }
    return res, per_q


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    ap.add_argument("--dataset", choices=["locomo", "lme"], required=True)
    ap.add_argument("--data", default=None)
    ap.add_argument("--lme-n", type=int, default=40, help="LongMemEval-S: first N questions in file order")
    ap.add_argument("--label", default="")
    ap.add_argument("--store-root", default="/tmp/fl-activate-acc")
    ap.add_argument("--keep-store", action="store_true")
    ap.add_argument("--json-out", type=Path, required=True)
    ap.add_argument("--per-q-out", type=Path, default=None)
    args = ap.parse_args()

    path = find_data(args.dataset, args.data)
    out = {
        "harness": "benchmarks/activate_accuracy_bench.py",
        "label": args.label,
        "dataset": args.dataset,
        "data_path": str(path),
        "data_sha256": sha256(path),
        "git_head": git_rev(),
        "versions": {p: metadata.version(p) for p in ("fluctlightdb", "fluctlightdb-native")},
        "native_module": __import__("fluctlightdb_native").__file__,
        "env": {k: v for k, v in os.environ.items() if k.startswith("FLUCTLIGHT_")},
        "python": platform.python_version(),
        "started_at": time.strftime("%Y-%m-%dT%H:%M:%S%z"),
        "load_before": loadavg(),
    }
    t0 = time.perf_counter()
    res, per_q = (run_locomo if args.dataset == "locomo" else run_lme)(path, args)
    out["wall_s"] = round(time.perf_counter() - t0, 1)
    out["load_after"] = loadavg()
    out["result"] = res
    out["env_after_connect"] = {k: v for k, v in os.environ.items() if k.startswith("FLUCTLIGHT_")}
    out["finished_at"] = time.strftime("%Y-%m-%dT%H:%M:%S%z")
    args.json_out.parent.mkdir(parents=True, exist_ok=True)
    args.json_out.write_text(json.dumps(out, indent=2))
    if args.per_q_out:
        args.per_q_out.write_text(json.dumps(per_q))
    print(json.dumps(res, indent=2))
    return 0


if __name__ == "__main__":
    sys.exit(main())

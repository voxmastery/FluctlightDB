"""End-to-end dream driver: inputs -> normalize -> outcomes -> FluctlightDB -> clusters -> contrast -> cards -> /memory."""

from __future__ import annotations

import argparse
import json
import os
import sys
import time
from collections import Counter
from pathlib import Path

from .cluster import agglomerative, cluster_text, load_embedder, similarity_matrix, tokens
from .contrast import Family, Item, build_evidence
from .export import export_memory, validate_memory
from .ledger import CostLedger
from .normalize import normalize_dir
from .outcome import UNKNOWN, classify
from .store import BrainStore
from .synthesize import choose_synthesizer


def find_inputs(path: Path) -> Path:
    path = Path(path)
    if (path / "inputs").is_dir():
        return path / "inputs"
    return path


def run_pipeline(
    inputs: Path,
    memory: Path,
    *,
    work: Path | None = None,
    logs: Path | None = None,
    offline: bool = False,
    model: str | None = None,
    threshold: float = 0.45,
    notes: bool = True,
    model_dir: str | None = None,
    llm_outcome_fallback: bool = False,
) -> dict:
    t0 = time.time()
    inputs = find_inputs(Path(inputs))
    memory = Path(memory)
    work = Path(work or (memory.parent / ".fluctlight-dream-work" if str(memory) != "/memory" else "/tmp/fluctlight-dream"))
    logs = Path(logs or work / "logs")
    logs.mkdir(parents=True, exist_ok=True)
    work.mkdir(parents=True, exist_ok=True)

    ledger = CostLedger(logs / "cost-ledger.jsonl")
    synth = choose_synthesizer(offline, model, ledger)

    trajs = normalize_dir(inputs)
    fallback = None
    if llm_outcome_fallback and hasattr(synth, "classify_outcome"):
        fallback = synth.classify_outcome
    outcomes = [classify(t.trailing_user, fallback) for t in trajs]

    embedder, embed_src = load_embedder(model_dir)
    texts = [cluster_text(t) or t.doc_id for t in trajs]
    vectors = embedder.encode_batch(texts) if texts else []
    if len(trajs) > 1:
        labels = agglomerative(similarity_matrix(texts, vectors), threshold)
    else:
        labels = [0] * len(trajs)

    store = BrainStore(work / "brain", embedder=embedder).open()
    families: dict[int, Family] = {}
    order_keys = [(t.first_timestamp() or "", i) for i, t in enumerate(trajs)]
    order_rank = {i: r for r, (_, i) in enumerate(sorted(order_keys))}
    for i, (t, o) in enumerate(zip(trajs, outcomes)):
        cid = f"family-{labels[i]:03d}"
        store.ingest(t, o.label, cid)
        families.setdefault(labels[i], Family(cid)).items.append(Item(t, o.label, order_rank[i]))
    consolidation = store.consolidate()

    background = [tokens(x) for x in texts]
    cards = []
    for label in sorted(families):
        ev = build_evidence(families[label], store=store, background=background)
        cards.append((ev, synth.synthesize(ev)))

    export_report = export_memory(memory, cards, notes=notes)
    local_check = validate_memory(memory)
    ledger_summary = ledger.write_summary(logs / "cost-summary.json")

    result = {
        "inputs": str(inputs),
        "memory": str(memory),
        "trajectories": len(trajs),
        "formats": dict(Counter(t.fmt for t in trajs)),
        "outcomes": dict(Counter(o.label for o in outcomes)),
        "outcome_methods": dict(Counter(o.method for o in outcomes)),
        "families": len(families),
        "family_sizes": {families[k].cluster_id: len(families[k].items) for k in sorted(families)},
        "embedder": {"name": getattr(embedder, "model", None), "tier": getattr(embedder, "tier", None), "source": embed_src},
        "fluctlightdb": consolidation,
        "synthesizer": getattr(synth, "name", type(synth).__name__),
        "cards": [{"slug": ev.slug, "synthesizer": c.synthesizer, "pass": ev.n_pass, "fail": ev.n_fail, "unknown": ev.n_unknown} for ev, c in cards],
        "parse_warnings": {t.doc_id: t.warnings for t in trajs if t.warnings},
        "export": {k: export_report.get(k) for k in ("total_bytes", "file_count")},
        "local_check": {k: local_check[k] for k in ("ok", "errors", "total_bytes", "file_count")},
        "usage": ledger_summary,
        "elapsed_sec": round(time.time() - t0, 2),
    }
    (logs / "fluctlightdb-dream-result.json").write_text(json.dumps(result, indent=2, default=str) + "\n", encoding="utf-8")
    return result


def main(argv: list[str] | None = None) -> int:
    p = argparse.ArgumentParser(description="FluctlightDB FrontierMemory dream driver")
    p.add_argument("--inputs", type=Path, default=Path("/evidence/inputs"))
    p.add_argument("--memory", type=Path, default=Path("/memory"))
    p.add_argument("--work", type=Path, default=None)
    p.add_argument("--logs", type=Path, default=None)
    p.add_argument("--model", default=os.environ.get("FLUCTLIGHT_FM_MODEL"))
    p.add_argument("--offline", action="store_true", help="never call a model API; deterministic rule cards")
    p.add_argument("--threshold", type=float, default=0.45)
    p.add_argument("--no-notes", action="store_true")
    p.add_argument("--model-dir", default=None, help="local embedder model directory")
    p.add_argument("--llm-outcome-fallback", action="store_true")
    a = p.parse_args(argv)
    offline = a.offline or os.environ.get("FLUCTLIGHT_FM_OFFLINE") == "1"
    res = run_pipeline(a.inputs, a.memory, work=a.work, logs=a.logs, offline=offline, model=a.model,
                       threshold=a.threshold, notes=not a.no_notes, model_dir=a.model_dir,
                       llm_outcome_fallback=a.llm_outcome_fallback)
    print(json.dumps({k: res[k] for k in ("trajectories", "formats", "outcomes", "families", "synthesizer", "local_check", "usage")}, indent=2))
    return 0 if res["local_check"]["ok"] else 1


if __name__ == "__main__":
    sys.exit(main())

#!/usr/bin/env python3
"""D1 — zero-dependency memory: write N real LoCoMo turns and recall, with no model or network.

What is measured (all from this process, nothing estimated):
  * Python-level network activity during write+recall: every call to socket.connect /
    connect_ex / create_connection / getaddrinfo, http.client request, urllib urlopen is
    counted (monkeypatched).  Native (Rust) code does not go through these hooks, so this is
    paired with:
  * network-namespace mode: the same write+recall is re-run under ``unshare -rn`` (no
    interfaces except a down loopback).  Pass = every write and recall returned without error.
  * model-client imports: whether any LLM / embedding client module (openai, anthropic,
    sentence_transformers, torch, transformers, mem0, ...) is present in sys.modules after
    the run.  No module present + zero sockets => zero model calls and zero tokens.
  * wall time for the writes (per 1k) and per-recall latency, with load average recorded.

Competitor adapters (Mem0 OSS, Supermemory) are attempted only if their package imports
and they can run without an API key; otherwise they are recorded as "not run" with the
reason.  Their costs are never estimated.

Usage:
  python benchmarks/differentiators/d1_zero_dependency.py --n 1000 --out result.json
"""
from __future__ import annotations

import argparse
import json
import os
import shutil
import socket
import subprocess
import sys
import tempfile
import time
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
from _common import ctx_key, flatten_turns, load_locomo, loadavg, questions_for  # noqa: E402

MODEL_MODULES = [
    "openai", "anthropic", "cohere", "google.generativeai", "mistralai", "ollama",
    "sentence_transformers", "transformers", "torch", "onnxruntime", "tiktoken",
    "httpx", "requests", "aiohttp", "mem0", "supermemory", "litellm", "langchain_openai",
]

NET_COUNTS: dict[str, int] = {}
NET_TARGETS: list[str] = []


def _install_net_hooks() -> None:
    import http.client
    import urllib.request

    def wrap(owner, name, label):
        orig = getattr(owner, name)

        def hooked(*a, **k):
            NET_COUNTS[label] = NET_COUNTS.get(label, 0) + 1
            if len(NET_TARGETS) < 20:
                NET_TARGETS.append(f"{label}:{a[1:2]!r}"[:120])
            return orig(*a, **k)

        setattr(owner, name, hooked)

    wrap(socket.socket, "connect", "socket.connect")
    wrap(socket.socket, "connect_ex", "socket.connect_ex")
    wrap(socket, "create_connection", "socket.create_connection")
    wrap(socket, "getaddrinfo", "socket.getaddrinfo")
    wrap(http.client.HTTPConnection, "request", "http.client.request")
    wrap(urllib.request, "urlopen", "urllib.urlopen")


def run_fluctlight(n: int, recall_k: int = 5, max_questions: int = 200) -> dict:
    import fluctlightdb

    data = load_locomo()
    turns = flatten_turns(data, n)
    qs = questions_for(data, turns)[:max_questions]
    tmp = tempfile.mkdtemp(prefix="d1_fl_")
    path = os.path.join(tmp, "d1.flct")
    out: dict = {"n_turns": len(turns), "n_questions": len(qs)}
    errors: list[str] = []
    try:
        brain = fluctlightdb.FluctlightBrain.connect_agent(path)
        out["load_before_write"] = loadavg()
        t0 = time.perf_counter()
        for t in turns:
            try:
                brain.experience(t["text"], context=ctx_key(t))
            except Exception as e:  # recorded, not hidden
                errors.append(f"write:{type(e).__name__}:{e}"[:200])
        write_s = time.perf_counter() - t0
        out["load_after_write"] = loadavg()
        out["write_total_s"] = round(write_s, 4)
        out["write_s_per_1k"] = round(write_s / max(1, len(turns)) * 1000, 4)

        hits = 0
        lat: list[float] = []
        out["load_before_recall"] = loadavg()
        for q in qs:
            t1 = time.perf_counter()
            try:
                r = brain.recall(q["question"], limit=recall_k)
            except Exception as e:
                errors.append(f"recall:{type(e).__name__}:{e}"[:200])
                continue
            lat.append(time.perf_counter() - t1)
            ctxs = {h.get("context", "") for h in r.get("hits", [])[:recall_k]}
            if any(f"{q['sample_id']}|{e}" in ctxs for e in q["evidence"]):
                hits += 1
        out["load_after_recall"] = loadavg()
        lat.sort()
        if lat:
            out["recall_ms_p50"] = round(lat[len(lat) // 2] * 1000, 3)
            out["recall_ms_p95"] = round(lat[min(len(lat) - 1, int(len(lat) * 0.95))] * 1000, 3)
            out["recall_ms_mean"] = round(sum(lat) / len(lat) * 1000, 3)
        out[f"recall_at_{recall_k}_any_evidence"] = round(hits / max(1, len(qs)), 4)
        out["recall_hits"] = hits
        brain.checkpoint()
    finally:
        shutil.rmtree(tmp, ignore_errors=True)
    out["errors"] = errors[:10]
    out["error_count"] = len(errors)
    out["pass"] = len(errors) == 0
    return out


def try_mem0() -> dict:
    try:
        import mem0  # noqa: F401
    except Exception as e:
        return {"status": "not run", "reason": f"package not installed ({type(e).__name__}); "
                "Mem0 OSS default config also needs an LLM + embedder (OpenAI key by default); "
                "paid APIs are out of scope for this benchmark"}
    if not os.environ.get("OPENAI_API_KEY"):
        return {"status": "not run", "reason": "mem0 imported but default Memory() needs "
                "OPENAI_API_KEY for LLM extraction + embeddings; no key used here"}
    return {"status": "not run", "reason": "API keys deliberately not used (no paid calls)"}


def try_supermemory() -> dict:
    try:
        import supermemory  # noqa: F401
    except Exception as e:
        return {"status": "not run", "reason": f"package not installed ({type(e).__name__}); "
                "the Supermemory SDK is a hosted-API client and needs an API key"}
    return {"status": "not run", "reason": "hosted API client; API keys deliberately not used"}


def inner(n: int) -> dict:
    _install_net_hooks()
    res = run_fluctlight(n)
    res["python_net_calls"] = dict(NET_COUNTS)
    res["python_net_call_total"] = sum(NET_COUNTS.values())
    res["python_net_targets_sample"] = NET_TARGETS
    res["model_modules_loaded"] = sorted(m for m in MODEL_MODULES if m in sys.modules)
    return res


def main() -> None:
    ap = argparse.ArgumentParser()
    ap.add_argument("--n", type=int, default=1000)
    ap.add_argument("--out", default="")
    ap.add_argument("--inner", action="store_true", help="internal: run once and print JSON")
    ap.add_argument("--skip-netns", action="store_true")
    args = ap.parse_args()

    if args.inner:
        print("__D1_JSON__" + json.dumps(inner(args.n)))
        return

    import importlib.metadata as md

    report: dict = {
        "benchmark": "d1_zero_dependency",
        "fluctlightdb_version": md.version("fluctlightdb"),
        "fluctlightdb_native_version": md.version("fluctlightdb-native"),
        "python": sys.version.split()[0],
        "n_requested": args.n,
        "dataset": os.environ.get("LOCOMO_JSON", "/workspace/fl-evals/data/locomo10.json"),
    }

    def sub(cmd_prefix: list[str]) -> dict:
        cmd = cmd_prefix + [sys.executable, os.path.abspath(__file__), "--inner", "--n", str(args.n)]
        p = subprocess.run(cmd, capture_output=True, text=True, timeout=1800)
        for line in p.stdout.splitlines():
            if line.startswith("__D1_JSON__"):
                d = json.loads(line[len("__D1_JSON__"):])
                d["exit_code"] = p.returncode
                return d
        return {"pass": False, "exit_code": p.returncode, "stderr_tail": p.stderr[-800:]}

    report["instrumented"] = sub([])
    if args.skip_netns:
        report["network_namespace"] = {"status": "not run", "reason": "--skip-netns"}
    elif shutil.which("unshare"):
        probe = subprocess.run(["unshare", "-rn", "true"], capture_output=True)
        if probe.returncode == 0:
            r = sub(["unshare", "-rn"])
            r["isolation"] = "unshare -rn (new user+net namespace; no usable interfaces)"
            report["network_namespace"] = r
        else:
            report["network_namespace"] = {"status": "not run", "reason": "unshare -rn not permitted"}
    else:
        report["network_namespace"] = {"status": "not run", "reason": "unshare not available"}

    report["competitors"] = {"mem0_oss": try_mem0(), "supermemory": try_supermemory()}
    txt = json.dumps(report, indent=2)
    if args.out:
        Path(args.out).write_text(txt + "\n")
    print(txt)


if __name__ == "__main__":
    main()

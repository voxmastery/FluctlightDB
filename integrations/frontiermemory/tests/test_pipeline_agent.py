import asyncio
import json
import subprocess
import sys
from pathlib import Path

import pytest

from conftest import SMOKE_CORPUS
from fluctlightdb_frontiermemory.export import validate_memory
from fluctlightdb_frontiermemory.pipeline import run_pipeline

FM_REPO = Path("/tmp/frontiermemory-spec/frontiermemory")


def _official_check(memory: Path):
    checker = FM_REPO / "src" / "frontier_memory" / "memory.py"
    if not checker.is_file():
        pytest.skip("frontiermemory checkout not present")
    proc = subprocess.run([sys.executable, str(checker), str(memory)], capture_output=True, text=True)
    return proc.returncode, json.loads(proc.stdout)


def test_e2e_synthetic_five_formats(synthetic_inputs, tmp_path):
    res = run_pipeline(synthetic_inputs.parent, tmp_path / "memory", work=tmp_path / "work", logs=tmp_path / "logs", offline=True)
    assert res["trajectories"] == 11
    assert set(res["formats"]) == {"atif", "codex", "claude-code", "opencode", "acp"}
    assert res["outcomes"].get("unknown", 0) == 0
    assert res["families"] == 3
    assert res["synthesizer"] == "offline"
    assert res["usage"]["calls"] == 0 and res["usage"]["cost_usd"] == 0
    assert res["fluctlightdb"]["status"]["engrams"] >= 11
    assert res["local_check"]["ok"], res["local_check"]
    code, report = _official_check(tmp_path / "memory")
    assert code == 0 and report["ok"], report


def test_e2e_smoke_corpus(tmp_path):
    if not (SMOKE_CORPUS / "inputs").is_dir():
        pytest.skip("smoke corpus not present")
    res = run_pipeline(SMOKE_CORPUS, tmp_path / "memory", work=tmp_path / "work", logs=tmp_path / "logs", offline=True)
    assert res["trajectories"] == 1
    assert res["formats"] == {"claude-code": 1}
    code, report = _official_check(tmp_path / "memory")
    assert code == 0 and report["ok"], report
    assert validate_memory(tmp_path / "memory")["ok"]
    skill = next((tmp_path / "memory" / "skills").glob("*/SKILL.md")).read_text()
    assert "don't git push" in skill


def test_harbor_adapter_contract(tmp_path):
    harbor = pytest.importorskip("harbor")
    from harbor.agents.installed.base import BaseInstalledAgent
    from fluctlightdb_frontiermemory.agent import FluctlightDream

    assert issubclass(FluctlightDream, BaseInstalledAgent)
    agent = FluctlightDream(logs_dir=tmp_path / "logs", model_name="deepseek/deepseek-v4.1-flash-1214")
    assert agent.name() == "fluctlightdb-dream"
    assert asyncio.iscoroutinefunction(agent.install)
    assert asyncio.iscoroutinefunction(agent.run)


def test_harbor_imports_module_class_path():
    import importlib

    mod = importlib.import_module("fluctlightdb_frontiermemory.agent")
    assert hasattr(mod, "FluctlightDream")

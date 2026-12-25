import json

import pytest

from fluctlightdb_frontiermemory.ledger import CostLedger
from fluctlightdb_frontiermemory.synthesize import (
    ClusterEvidence,
    OfflineSynthesizer,
    OpenRouterSynthesizer,
    choose_synthesizer,
)


def _ev():
    return ClusterEvidence(cluster_id="family-000", slug="family-000-demo", title="demo", keywords=["demo"], n_pass=2, n_fail=1, n_unknown=0)


def test_choose_offline_without_key(monkeypatch, tmp_path):
    monkeypatch.delenv("OPENROUTER_API_KEY", raising=False)
    monkeypatch.delenv("OPENAI_API_KEY", raising=False)
    led = CostLedger(tmp_path / "ledger.jsonl")
    assert isinstance(choose_synthesizer(False, "deepseek/deepseek-v4.1-flash-1214", led), OfflineSynthesizer)
    assert led.summary()["cost_usd"] == 0


def test_choose_offline_flag_even_with_key(monkeypatch, tmp_path):
    monkeypatch.setenv("OPENROUTER_API_KEY", "test-key")
    led = CostLedger()
    assert isinstance(choose_synthesizer(True, "x/y", led), OfflineSynthesizer)


def test_openrouter_requires_key(monkeypatch):
    monkeypatch.delenv("OPENROUTER_API_KEY", raising=False)
    monkeypatch.delenv("OPENAI_API_KEY", raising=False)
    with pytest.raises(ValueError):
        OpenRouterSynthesizer("deepseek/x", CostLedger())


def test_mocked_openrouter_call_and_ledger(tmp_path):
    seen = {}

    def transport(url, headers, body, timeout):
        seen["url"] = url
        seen["auth"] = headers["Authorization"]
        seen["body"] = json.loads(body)
        resp = {
            "choices": [{"message": {"content": "DESCRIPTION: Use when editing the demo.\n## Do\n- Verify first.\n+ leaked diff line"}}],
            "usage": {"prompt_tokens": 1000, "completion_tokens": 200, "cost": 0.000034, "prompt_tokens_details": {"cached_tokens": 100}},
        }
        return 200, json.dumps(resp).encode()

    led = CostLedger(tmp_path / "ledger.jsonl", mode="llm")
    s = OpenRouterSynthesizer("openrouter/deepseek/deepseek-v4.1-flash-1214", led, api_key="k", transport=transport)
    card = s.synthesize(_ev())
    assert seen["url"] == "https://openrouter.ai/api/v1/chat/completions"
    assert seen["auth"] == "Bearer k"
    assert seen["body"]["model"] == "deepseek/deepseek-v4.1-flash-1214"
    assert card.synthesizer == "openrouter"
    assert card.description == "Use when editing the demo."
    assert "leaked diff line" not in card.body
    summ = led.summary()
    assert summ["calls"] == 1 and summ["input_tokens"] == 1000 and summ["output_tokens"] == 200
    assert summ["cached_tokens"] == 100 and summ["cost_usd"] == pytest.approx(0.000034)
    assert (tmp_path / "ledger.jsonl").read_text().count("\n") == 1


def test_price_table_fallback_when_no_provider_cost():
    def transport(url, headers, body, timeout):
        return 200, json.dumps({"choices": [{"message": {"content": "## Do\n- x"}}], "usage": {"prompt_tokens": 1_000_000, "completion_tokens": 1_000_000}}).encode()

    led = CostLedger()
    s = OpenRouterSynthesizer("deepseek/deepseek-v4.1-flash-1214", led, api_key="k", transport=transport)
    s.synthesize(_ev())
    assert led.summary()["cost_usd"] == pytest.approx(0.13)


def test_failed_call_falls_back_to_offline_card():
    def transport(url, headers, body, timeout):
        return 500, b'{"error": "boom"}'

    led = CostLedger()
    s = OpenRouterSynthesizer("deepseek/deepseek-v4.1-flash-1214", led, api_key="k", transport=transport)
    card = s.synthesize(_ev())
    assert card.synthesizer == "offline-fallback"
    assert led.summary()["failed_calls"] == 1


def test_outcome_fallback_hook_mocked():
    def transport(url, headers, body, timeout):
        return 200, json.dumps({"choices": [{"message": {"content": "fail"}}], "usage": {"prompt_tokens": 10, "completion_tokens": 1}}).encode()

    led = CostLedger()
    s = OpenRouterSynthesizer("deepseek/deepseek-v4.1-flash-1214", led, api_key="k", transport=transport)
    assert s.classify_outcome("hmm, not sure about this one") == "fail"
    assert led.calls[0].purpose == "outcome-fallback"

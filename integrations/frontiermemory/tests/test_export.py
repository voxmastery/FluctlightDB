import os

from fluctlightdb_frontiermemory.export import export_memory, validate_memory
from fluctlightdb_frontiermemory.synthesize import ClusterEvidence, OfflineSynthesizer


def _card(slug="family-000-demo"):
    ev = ClusterEvidence(cluster_id="family-000", slug=slug, title="demo", keywords=["demo"], n_pass=1, n_fail=1, n_unknown=0,
                         pass_behaviors=["Verify before finishing."], fail_behaviors=["Skipping checks."])
    return ev, OfflineSynthesizer().synthesize(ev)


def test_export_layout_and_validation(tmp_path):
    rep = export_memory(tmp_path / "memory", [_card()])
    m = tmp_path / "memory"
    assert (m / "MEMORY.md").read_text().strip()
    assert (m / "skills" / "family-000-demo" / "SKILL.md").is_file()
    assert (m / "notes" / "MEMORY.md").is_file()
    assert (m / "notes" / "family-000-demo" / "MEMORY.md").is_file()
    assert rep["ok"], rep["errors"]
    skill = (m / "skills" / "family-000-demo" / "SKILL.md").read_text()
    assert skill.startswith("---\nname: family-000-demo")
    assert "Use when" in skill


def test_empty_export_still_has_memory_md(tmp_path):
    rep = export_memory(tmp_path / "memory", [])
    assert rep["ok"], rep["errors"]


def test_validator_catches_violations(tmp_path):
    m = tmp_path / "memory"
    export_memory(m, [_card()])
    (m / ".hidden").write_text("x")
    os.symlink(m / "MEMORY.md", m / "link.md")
    (m / "notes" / "orphan").mkdir()
    (m / "big.md").write_text("a" * 20_001)
    rep = validate_memory(m)
    assert not rep["ok"]
    errs = " ".join(rep["errors"])
    assert "dot" in errs and "not a regular file" in errs and "no MEMORY.md index" in errs and "exceeds" in errs


def test_offline_card_strips_diffs():
    ev, _ = _card()
    ev.user_rules = ["Follow this:\n```diff\n- old\n+ new\n```\nkeep bullets"]
    card = OfflineSynthesizer().synthesize(ev)
    assert "+ new" not in card.body and "- old" not in card.body

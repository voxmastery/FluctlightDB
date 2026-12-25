import importlib.metadata as md

from fluctlightdb_frontiermemory.cluster import agglomerative, load_embedder, similarity_matrix, cluster_text
from fluctlightdb_frontiermemory.contrast import Family, Item, build_evidence, resolve_preferences
from fluctlightdb_frontiermemory.normalize import normalize_dir
from fluctlightdb_frontiermemory.outcome import classify
from fluctlightdb_frontiermemory.store import BrainStore


def test_real_fluctlightdb_version():
    assert md.version("fluctlightdb") >= "0.5.25"
    assert md.version("fluctlightdb-native") >= "0.5.25"
    import fluctlightdb_native
    assert hasattr(fluctlightdb_native, "Brain") and hasattr(fluctlightdb_native, "BuiltinEmbedder")


def test_local_rust_embedder_loads():
    emb, src = load_embedder()
    v = emb.encode("fix failing pytest")
    assert len(v) > 0
    assert emb.tier != "lexical", src


def _families(inputs):
    trajs = normalize_dir(inputs)
    outs = [classify(t.trailing_user).label for t in trajs]
    emb, _ = load_embedder()
    texts = [cluster_text(t) for t in trajs]
    labels = agglomerative(similarity_matrix(texts, emb.encode_batch(texts)), 0.45)
    return trajs, outs, labels, emb


def test_clustering_recovers_three_families(synthetic_inputs):
    trajs, outs, labels, emb = _families(synthetic_inputs)
    groups = {}
    for t, l in zip(trajs, labels):
        groups.setdefault(l, set()).add(t.task[:20])
    assert len(groups) == 3
    assert all(len(v) == 1 for v in groups.values())


def test_ingest_sleep_consolidate_recall_and_lattice(synthetic_inputs, tmp_path):
    trajs, outs, labels, emb = _families(synthetic_inputs)
    store = BrainStore(tmp_path / "brain", embedder=emb).open()
    for t, o, l in zip(trajs, outs, labels):
        store.ingest(t, o, f"family-{l:03d}")
    rep = store.consolidate()
    assert rep["status"]["engrams"] >= len(trajs)
    assert "sleep" in rep and "consolidate" in rep
    hits = store.recall("pytest conftest failing", limit=5)
    assert hits
    assert any("pytest" in h.get("content", "") for h in hits)
    res = store.resolve("keep it to a few short lowercase bullets")
    assert isinstance(res, dict)


def test_contrastive_diff_pytest_family(synthetic_inputs, tmp_path):
    trajs, outs, labels, emb = _families(synthetic_inputs)
    store = BrainStore(tmp_path / "brain", embedder=emb).open()
    fams = {}
    for i, (t, o, l) in enumerate(zip(trajs, outs, labels)):
        store.ingest(t, o, f"family-{l:03d}")
        fams.setdefault(l, Family(f"family-{l:03d}")).items.append(Item(t, o, i))
    store.consolidate()
    evs = [build_evidence(f, store=store) for f in fams.values()]
    pytest_ev = next(e for e in evs if "pytest" in " ".join(e.keywords) or "conftest" in " ".join(e.keywords))
    assert pytest_ev.n_pass == 2 and pytest_ev.n_fail == 2
    joined = " ".join(pytest_ev.pass_behaviors).lower()
    assert "shell" in joined or "verify" in joined
    assert any("verify" in c.lower() or "tests" in c.lower() for c in pytest_ev.checks)
    assert pytest_ev.crystallized


def test_preference_supersession():
    current, superseded = resolve_preferences([
        (0, "please use long headings in the digest."),
        (5, "actually don't use long headings in the digest, use bullets instead."),
    ])
    assert any("don't use long headings" in c for c in current)
    assert any("please use long headings" in s for s in superseded)

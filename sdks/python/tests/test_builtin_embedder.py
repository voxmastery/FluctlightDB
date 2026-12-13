"""Built-in embedder bridge: EmbeddingBrain wrapper, resolver, cache, native Rust embedder."""

from __future__ import annotations

import importlib.util
import json
import os
import shutil
import struct
import tempfile
import unittest
from unittest import mock

from fluctlightdb.embed import EmbeddingBrain, fetch_model, resolve_embedder

_HAS_NATIVE = importlib.util.find_spec("fluctlightdb_native") is not None
_HAS_BUILTIN = False
if _HAS_NATIVE:
    import fluctlightdb_native

    _HAS_BUILTIN = hasattr(fluctlightdb_native, "BuiltinEmbedder")


class _FakeBrain:
    def __init__(self) -> None:
        self.calls: list[tuple] = []
        self.flag = "x"

    def experience(self, content, **kw):
        self.calls.append(("experience", content, kw))
        return {"ok": True}

    def wm_push(self, content, *, context="turn", salience=0.6, semantic_vector=None):
        self.calls.append(("wm_push", content, semantic_vector))

    def recall(self, cue, *, mode="auto", limit=8, semantic_vector=None):
        self.calls.append(("recall", cue, semantic_vector, limit))
        return {"hits": []}

    def activate(self, cue, semantic_vector=None, agent_id=None, limit=None):
        self.calls.append(("activate", cue, semantic_vector, agent_id, limit))
        return {"results": []}


def _write_tiny_static_model(path: str) -> None:
    toks = ["[PAD]", "[UNK]", "[CLS]", "[SEP]", "dark", "mode", "theme"]
    vocab = {t: i for i, t in enumerate(toks)}
    with open(os.path.join(path, "tokenizer.json"), "w") as f:
        json.dump({"normalizer": {"lowercase": True},
                   "model": {"type": "WordPiece", "unk_token": "[UNK]", "vocab": vocab}}, f)
    with open(os.path.join(path, "config.json"), "w") as f:
        json.dump({"normalize": True}, f)
    data = [float(i % 5) for i in range(len(toks) * 3)]
    header = json.dumps({"embeddings": {"dtype": "F32", "shape": [len(toks), 3],
                                        "data_offsets": [0, len(data) * 4]}}).encode()
    with open(os.path.join(path, "model.safetensors"), "wb") as f:
        f.write(struct.pack("<Q", len(header)) + header + struct.pack(f"<{len(data)}f", *data))


class TestEmbeddingBrainWrapper(unittest.TestCase):
    def test_injects_vectors_and_forwards(self) -> None:
        inner = _FakeBrain()
        brain = EmbeddingBrain(inner, lambda t: [float(len(t)), 1.0])
        brain.experience("User prefers dark mode", context="settings")
        brain.activate("theme preference", limit=3)
        self.assertEqual(inner.calls[0][2]["semantic_vector"], [22.0, 1.0])
        self.assertEqual(inner.calls[1][2], [16.0, 1.0])
        self.assertEqual(inner.calls[1][4], 3)
        self.assertEqual(brain.flag, "x")
        brain.flag = "y"
        self.assertEqual(inner.flag, "y")

    def test_turn_workflow_gets_vectors(self) -> None:
        inner = _FakeBrain()
        brain = EmbeddingBrain(inner, lambda t: [float(len(t))])
        brain.wm_push("dark mode", context="settings")
        brain.recall("theme", limit=2)
        brain.recall("x", semantic_vector=[7.0])
        self.assertEqual(inner.calls[0], ("wm_push", "dark mode", [9.0]))
        self.assertEqual(inner.calls[1], ("recall", "theme", [5.0], 2))
        self.assertEqual(inner.calls[2][2], [7.0])

    def test_explicit_vector_wins(self) -> None:
        inner = _FakeBrain()
        brain = EmbeddingBrain(inner, lambda t: [9.0])
        brain.experience("a", semantic_vector=[1.0])
        brain.activate("b", [2.0])
        self.assertEqual(inner.calls[0][2]["semantic_vector"], [1.0])
        self.assertEqual(inner.calls[1][2], [2.0])

    def test_resolver(self) -> None:
        self.assertIsNone(resolve_embedder(None))

        class Enc:
            def encode(self, text):
                return [[0.5, 0.5]]

        fn = resolve_embedder(Enc())
        self.assertEqual(EmbeddingBrain(_FakeBrain(), fn)._vec("x"), [0.5, 0.5])
        self.assertIs(resolve_embedder(len), len)
        with self.assertRaises(TypeError):
            resolve_embedder(42)

    def test_offline_fetch_refuses_network(self) -> None:
        tmp = tempfile.mkdtemp(prefix="flct-models-")
        self.addCleanup(shutil.rmtree, tmp, ignore_errors=True)
        with mock.patch.dict(os.environ, {"FLUCTLIGHT_MODEL_DIR": tmp, "FLUCTLIGHT_OFFLINE": "1"}):
            with self.assertRaises(FileNotFoundError):
                fetch_model("potion-base-8M")
            with self.assertRaises(ValueError):
                fetch_model("no-such-model")


@unittest.skipUnless(_HAS_BUILTIN, "native extension with BuiltinEmbedder not installed")
class TestNativeBuiltinEmbedder(unittest.TestCase):
    def test_lexical_tier_needs_no_weights(self) -> None:
        from fluctlightdb.embed import BuiltinEmbedder

        emb = BuiltinEmbedder(tier="lexical")
        self.assertEqual(emb.dim, 256)
        a, b, c = emb.encode_batch(["invoice #4821", "invoice #4821 paid", "invoice #4822 paid"])
        dot = lambda x, y: sum(i * j for i, j in zip(x, y))  # noqa: E731
        self.assertGreater(dot(a, b), dot(a, c))

    def test_static_tier_from_local_dir(self) -> None:
        from fluctlightdb.embed import BuiltinEmbedder

        tmp = tempfile.mkdtemp(prefix="flct-tiny-model-")
        self.addCleanup(shutil.rmtree, tmp, ignore_errors=True)
        _write_tiny_static_model(tmp)
        emb = BuiltinEmbedder(tier="static", model_dir=tmp)
        self.assertEqual(emb.dim, 3)
        v = emb.encode("dark mode")
        self.assertAlmostEqual(sum(x * x for x in v), 1.0, places=5)
        res = BuiltinEmbedder(tier="resonance", model_dir=tmp)
        self.assertEqual(res.dim, 3 + 256)

    def test_connect_embedded_with_embedder(self) -> None:
        from fluctlightdb import connect_embedded
        from fluctlightdb.embed import BuiltinEmbedder

        tmp = tempfile.mkdtemp(prefix="flct-embedded-emb-")
        self.addCleanup(shutil.rmtree, tmp, ignore_errors=True)
        brain = connect_embedded(os.path.join(tmp, "brain"), embedder=BuiltinEmbedder(tier="lexical"))
        self.assertIsInstance(brain, EmbeddingBrain)
        brain.experience("Invoice #4821 was paid on Monday", context="billing", salience=0.8)
        brain.experience("Order ORD-99812 shipped via DHL", context="orders", salience=0.8)
        out = brain.activate("status of invoice #4821", limit=3)
        self.assertIsInstance(out, dict)
        hits = out.get("recalls") or out.get("results") or []
        self.assertTrue(hits, out)
        self.assertIn("#4821", hits[0]["episode"]["content"])


if __name__ == "__main__":
    unittest.main()

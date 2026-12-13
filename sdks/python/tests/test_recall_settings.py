"""Vector-recall settings: embedding_metric (cosine | dot) and recall_mode (calm | legacy)."""

from __future__ import annotations

import gc
import importlib.util
import os
import shutil
import tempfile
import unittest

_HAS_NATIVE = importlib.util.find_spec("fluctlightdb_native") is not None


@unittest.skipUnless(_HAS_NATIVE, "fluctlightdb[native] not installed")
class TestRecallSettings(unittest.TestCase):
    def setUp(self) -> None:
        self._env = {
            k: os.environ.pop(k, None)
            for k in ("FLUCTLIGHT_EMBEDDING_METRIC", "FLUCTLIGHT_RECALL_MODE")
        }
        self.tmp = tempfile.mkdtemp(prefix="flct-recall-settings-")
        self.addCleanup(shutil.rmtree, self.tmp, ignore_errors=True)

    def tearDown(self) -> None:
        for k, v in self._env.items():
            if v is not None:
                os.environ[k] = v

    def test_defaults_and_validation(self) -> None:
        from fluctlightdb import FluctlightBrain

        brain = FluctlightBrain.new()
        self.assertEqual(brain.embedding_metric, "cosine")
        self.assertEqual(brain.recall_mode, "calm")
        brain.set_embedding_metric("dot")
        brain.set_recall_mode("legacy")
        self.assertEqual((brain.embedding_metric, brain.recall_mode), ("dot", "legacy"))
        with self.assertRaises(ValueError):
            brain.set_embedding_metric("l2")
        with self.assertRaises(ValueError):
            brain.set_recall_mode("fastest")
        with self.assertRaises(ValueError):
            FluctlightBrain.new(recall_mode="nope")
        self.assertEqual(FluctlightBrain.new(embedding_metric="dot").embedding_metric, "dot")

    def test_settings_are_saved_with_the_store(self) -> None:
        from fluctlightdb import connect_embedded

        path = os.path.join(self.tmp, "brain")
        brain = connect_embedded(path, embedding_metric="dot", recall_mode="legacy")
        self.assertEqual((brain.embedding_metric, brain.recall_mode), ("dot", "legacy"))
        brain.experience("Jon: a first note", semantic_vector=[1.0, 0.0, 0.0])
        brain.checkpoint()
        del brain
        gc.collect()

        # Reopened without arguments: the store keeps its settings.
        brain = connect_embedded(path)
        self.assertEqual((brain.embedding_metric, brain.recall_mode), ("dot", "legacy"))
        # Changed without any write: closing the store saves it.
        brain.set_recall_mode("calm")
        del brain
        gc.collect()
        brain = connect_embedded(path)
        self.assertEqual((brain.embedding_metric, brain.recall_mode), ("dot", "calm"))

    def test_calm_lifts_the_named_speaker(self) -> None:
        from fluctlightdb import FluctlightBrain

        brain = FluctlightBrain.new()
        ids = {}
        for who, text in (
            ("Caroline", "the garden finally produced ripe tomatoes"),
            ("Melanie", "our garden finally produced ripe tomatoes"),
        ):
            r = brain.experience(f"{who}: {text}", semantic_vector=[0.2, 0.9, 0.1])
            ids[who] = r["engram_id"]
        for cue, who in (("what did MELANIE grow?", "Melanie"), ("what did caroline grow?", "Caroline")):
            res = brain.activate(cue, semantic_vector=[0.9, -0.1, 0.0], limit=2)
            self.assertEqual(res["recalls"][0]["engram_id"], ids[who], cue)


if __name__ == "__main__":
    unittest.main()

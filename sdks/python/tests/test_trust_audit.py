"""D2 trust and audit: provenance ranking and recall explainability (embedded brain).

These tests describe what fluctlightdb 0.5.22 exposes today.  Gaps are written as
``expectedFailure`` with the reason, not hidden.
"""

from __future__ import annotations

import importlib.util
import os
import shutil
import tempfile
import unittest

_HAS_NATIVE = importlib.util.find_spec("fluctlightdb_native") is not None

CLAIM = "The staging database password rotates every Tuesday at 09:00 UTC"
QUESTION = "When does the staging database password rotate?"
DISTRACTORS = [
    "Lunch on Friday is pizza in the third floor kitchen",
    "The production cluster runs in eu-west-1 with three replicas",
    "Release notes are drafted by the docs team every sprint",
    "The staging web server restarts nightly after the deploy job",
    "Password managers are required for all contractors",
]


@unittest.skipUnless(_HAS_NATIVE, "fluctlightdb[native] not installed")
class TestProvenanceRanking(unittest.TestCase):
    def _brain(self):
        from fluctlightdb import FluctlightBrain

        tmp = tempfile.mkdtemp(prefix="flct-trust-")
        self.addCleanup(shutil.rmtree, tmp, ignore_errors=True)
        return FluctlightBrain.connect_agent(os.path.join(tmp, "brain"))

    def _store(self, brain, verified_first: bool = False) -> tuple[str, str]:
        for d in DISTRACTORS:
            brain.experience(d, context="chat")

        def chat() -> str:
            return brain.experience(CLAIM, context="chat")["engram_id"]

        def tool() -> str:
            return brain.experience(
                CLAIM,
                context="tool",
                verified=True,
                provenance_kind="tool_grounded",
                source_uri="file://ops/rotation.yaml",
            )["engram_id"]

        if verified_first:
            v = tool()
            c = chat()
        else:
            c = chat()
            v = tool()
        return v, c

    def _check(self, verified_first: bool) -> None:
        brain = self._brain()
        v_id, c_id = self._store(brain, verified_first)
        self.assertNotEqual(v_id, c_id, "same text from two sources must stay two engrams")

        act = brain.activate(QUESTION, limit=5)["recalls"]
        ids = [r["engram_id"] for r in act]
        self.assertIn(v_id, ids)
        self.assertIn(c_id, ids)
        self.assertLess(ids.index(v_id), ids.index(c_id), "verified copy must rank above chat copy")
        top = act[ids.index(v_id)]
        self.assertTrue(top["verified"])
        self.assertEqual(top["episode"]["provenance"]["kind"], "tool_grounded")
        self.assertEqual(top["episode"]["provenance"]["source_uri"], "file://ops/rotation.yaml")
        chat_hit = act[ids.index(c_id)]
        self.assertFalse(chat_hit["verified"])
        self.assertTrue(chat_hit.get("trust_note"), "unverified hit should carry a trust note")

        hits = brain.recall(QUESTION, limit=5)["hits"]
        hids = [h["engram_id"] for h in hits]
        self.assertIn(v_id, hids)
        self.assertIn(c_id, hids)
        self.assertLess(hids.index(v_id), hids.index(c_id))
        self.assertTrue(hits[hids.index(v_id)]["verified"])

    def test_verified_ranks_first_when_stored_after_chat(self) -> None:
        self._check(verified_first=False)

    def test_chat_duplicate_of_verified_claim_is_gated(self) -> None:
        # Verified copy stored first: the later identical chat claim is rejected by the
        # separation gate (0.5.22 behaviour), so the verified engram is the only copy and
        # is returned first.  Recency cannot push an unverified duplicate above it.
        brain = self._brain()
        for d in DISTRACTORS:
            brain.experience(d, context="chat")
        v = brain.experience(
            CLAIM, context="tool", verified=True,
            provenance_kind="tool_grounded", source_uri="file://ops/rotation.yaml",
        )
        c = brain.experience(CLAIM, context="chat")
        self.assertFalse(v["gate_rejected"])
        self.assertTrue(c["gate_rejected"])
        self.assertIn("separation gate", c["gate_reason"] or "")
        act = brain.activate(QUESTION, limit=5)["recalls"]
        self.assertEqual(act[0]["engram_id"], v["engram_id"])
        self.assertTrue(act[0]["verified"])
        same_text = [r for r in act if r["episode"]["content"] == CLAIM]
        self.assertEqual(len(same_text), 1)
        hits = brain.recall(QUESTION, limit=5)["hits"]
        self.assertEqual(hits[0]["engram_id"], v["engram_id"])


@unittest.skipUnless(_HAS_NATIVE, "fluctlightdb[native] not installed")
class TestRecallTrace(unittest.TestCase):
    """Does a recall result say *why* it came back?"""

    def setUp(self) -> None:
        from fluctlightdb import FluctlightBrain

        tmp = tempfile.mkdtemp(prefix="flct-trace-")
        self.addCleanup(shutil.rmtree, tmp, ignore_errors=True)
        self.brain = FluctlightBrain.connect_agent(os.path.join(tmp, "brain"))
        for d in DISTRACTORS:
            self.brain.experience(d, context="chat")
        self.brain.experience(CLAIM, context="chat")

    def test_activate_exposes_scores_and_trust_fields(self) -> None:
        # What exists: numeric scores and provenance/trust fields per hit.
        r = self.brain.activate(QUESTION, limit=3)
        self.assertIn("hops", r)
        self.assertIn("active_neurons", r)
        hit = r["recalls"][0]
        for key in ("activation", "completion_strength", "separation_index", "verified", "trust_note"):
            self.assertIn(key, hit)

    def test_recall_exposes_lane_and_score(self) -> None:
        r = self.brain.recall(QUESTION, limit=3)
        self.assertTrue(r["lanes_used"])
        hit = r["hits"][0]
        for key in ("lane", "score", "verified", "context"):
            self.assertIn(key, hit)

    @unittest.expectedFailure
    def test_recall_explains_shared_terms(self) -> None:
        # Gap (0.5.22): no per-hit list of matched query terms in activate() or recall().
        hit = self.brain.recall(QUESTION, limit=3)["hits"][0]
        keys = set(hit)
        self.assertTrue(keys & {"matched_terms", "shared_terms", "explain", "why"})

    @unittest.expectedFailure
    def test_recall_explains_graph_path_or_concept(self) -> None:
        # Gap (0.5.22): activate() reports aggregate ``hops`` for the whole query but no
        # per-hit graph path, linking engram, or concept/schema id that caused the hit.
        hit = self.brain.activate(QUESTION, limit=3)["recalls"][0]
        keys = set(hit)
        self.assertTrue(keys & {"path", "via", "graph_path", "concept", "schema_id", "explain"})


if __name__ == "__main__":
    unittest.main()

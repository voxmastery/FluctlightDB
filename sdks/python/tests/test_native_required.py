"""Embedded mode must use the native Rust engine or fail loudly — never run silently without it.

Covers both cases on every machine:
- missing native engine (simulated by blocking the ``fluctlightdb_native`` import);
- installed native engine (a stand-in module, plus the real extension when it is installed).
"""

from __future__ import annotations

import importlib.util
import os
import shutil
import sys
import tempfile
import types
import unittest
import warnings
from unittest import mock

import fluctlightdb
from fluctlightdb import worker as worker_mod
from fluctlightdb.brain import NATIVE_INSTALL_HINT, NativeEngineMissingError

_HAS_REAL_NATIVE = importlib.util.find_spec("fluctlightdb_native") is not None
_EXPECTED_HINT = 'pip install "fluctlightdb[native]"'


class _FakeNativeBrain:
    def __init__(self, path: object = None) -> None:
        self.brain_path = path

    def __getattr__(self, name: str) -> object:
        # Stand-in engine: every other native method is a no-op.
        return lambda *args, **kwargs: None

    @classmethod
    def open(cls, path: str) -> "_FakeNativeBrain":
        return cls(path)

    @classmethod
    def open_readonly(cls, path: str) -> "_FakeNativeBrain":
        return cls(path)


def _fake_native_module() -> types.ModuleType:
    mod = types.ModuleType("fluctlightdb_native")
    mod.Brain = _FakeNativeBrain  # type: ignore[attr-defined]
    mod.__version__ = "0.0.0-test"  # type: ignore[attr-defined]
    return mod


class _ResetRecallSingletons(unittest.TestCase):
    def setUp(self) -> None:
        self._saved = (worker_mod._native_singleton, worker_mod._worker_singleton)
        worker_mod._native_singleton = None
        worker_mod._worker_singleton = None
        self.tmp = tempfile.mkdtemp(prefix="flct-native-required-")
        self.addCleanup(shutil.rmtree, self.tmp, ignore_errors=True)
        env = {k: v for k, v in os.environ.items() if k not in ("FLUCTLIGHT_BIN", "FLUCTLIGHT_NATIVE")}
        patcher = mock.patch.dict(os.environ, env, clear=True)
        patcher.start()
        self.addCleanup(patcher.stop)

    def tearDown(self) -> None:
        worker_mod._native_singleton, worker_mod._worker_singleton = self._saved


class TestNativeMissing(_ResetRecallSingletons):
    """`sys.modules[name] = None` makes `import name` raise ImportError, as if not installed."""

    def setUp(self) -> None:
        super().setUp()
        patcher = mock.patch.dict(sys.modules, {"fluctlightdb_native": None})
        patcher.start()
        self.addCleanup(patcher.stop)

    def test_hint_constant(self) -> None:
        self.assertEqual(NATIVE_INSTALL_HINT, _EXPECTED_HINT)

    def test_every_embedded_entry_point_fails_loudly(self) -> None:
        for name in (
            "connect",
            "connect_embedded",
            "connect_agent",
            "connect_chorus",
            "connect_index",
            "connect_brain",
            "connect_conv",
            "connect_muon",
        ):
            with self.subTest(entry_point=name):
                with self.assertRaises(NativeEngineMissingError) as ctx:
                    getattr(fluctlightdb, name)(os.path.join(self.tmp, name))
                self.assertIn(_EXPECTED_HINT, str(ctx.exception))
                # Still an ImportError, so existing `except ImportError` handlers keep working.
                self.assertIsInstance(ctx.exception, ImportError)

    def test_recall_client_without_native_or_worker_fails_loudly(self) -> None:
        missing_bin = os.path.join(self.tmp, "no-such-fluctlight")
        with self.assertRaises(NativeEngineMissingError) as ctx:
            worker_mod.get_recall_client(os.path.join(self.tmp, "brain"), bin_path=missing_bin)
        self.assertIn(_EXPECTED_HINT, str(ctx.exception))
        self.assertIn("FLUCTLIGHT_BIN", str(ctx.exception))

    def test_recall_client_worker_fallback_warns(self) -> None:
        fake_bin = os.path.join(self.tmp, "fluctlight")
        with open(fake_bin, "w", encoding="utf-8") as f:
            f.write("#!/bin/sh\n")
        sentinel = object()
        with mock.patch.object(worker_mod, "FluctlightWorker", return_value=sentinel) as fw:
            with warnings.catch_warnings(record=True) as caught:
                warnings.simplefilter("always")
                client = worker_mod.get_recall_client(
                    os.path.join(self.tmp, "brain"), bin_path=fake_bin
                )
        self.assertIs(client, sentinel)
        fw.assert_called_once()
        messages = [str(w.message) for w in caught if issubclass(w.category, RuntimeWarning)]
        self.assertTrue(
            any(_EXPECTED_HINT in m for m in messages),
            f"expected a RuntimeWarning naming {_EXPECTED_HINT!r}, got {messages!r}",
        )

    def test_doctor_reports_missing_native(self) -> None:
        from fluctlightdb.doctor import _check_native

        with mock.patch("importlib.util.find_spec", return_value=None):
            result = _check_native()
        self.assertFalse(result.ok)
        self.assertEqual(result.hint, _EXPECTED_HINT)


class TestNativeInstalled(_ResetRecallSingletons):
    """With an engine module importable, the native path is used and nothing warns."""

    def setUp(self) -> None:
        super().setUp()
        patcher = mock.patch.dict(sys.modules, {"fluctlightdb_native": _fake_native_module()})
        patcher.start()
        self.addCleanup(patcher.stop)

    def test_connect_embedded_uses_native(self) -> None:
        path = os.path.join(self.tmp, "embedded")
        with warnings.catch_warnings():
            warnings.simplefilter("error")
            brain = fluctlightdb.connect_embedded(path)
        self.assertIsInstance(brain._brain, _FakeNativeBrain)

    def test_recall_client_prefers_native(self) -> None:
        with mock.patch.object(worker_mod, "FluctlightWorker") as fw:
            with warnings.catch_warnings():
                warnings.simplefilter("error")
                client = worker_mod.get_recall_client(os.path.join(self.tmp, "brain"))
        self.assertIsInstance(client, worker_mod.FluctlightNative)
        fw.assert_not_called()


@unittest.skipUnless(_HAS_REAL_NATIVE, "fluctlightdb[native] not installed")
class TestRealNativeInstalled(_ResetRecallSingletons):
    def test_real_engine_round_trip(self) -> None:
        brain = fluctlightdb.connect_embedded(os.path.join(self.tmp, "real"))
        brain.turn_begin()
        brain.wm_push("User prefers dark mode", context="settings", salience=0.8)
        result = brain.recall("dark mode")
        hits = (result.get("hits") or result.get("recalls")) if isinstance(result, dict) else None
        self.assertTrue(hits, f"native engine should recall: {result!r}")


if __name__ == "__main__":
    unittest.main()

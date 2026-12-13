"""Built-in embedders: semantic recall without OpenAI, PyTorch or an embed server.

The vectors are computed by the pure-Rust fluctlight-embed crate inside the native
extension (fluctlightdb[native]). Model weights are not bundled: they are fetched from
a pinned Hugging Face revision on first use, SHA-256 verified, and cached under
FLUCTLIGHT_MODEL_DIR (default ~/.cache/fluctlightdb/models). Set FLUCTLIGHT_OFFLINE=1
to forbid downloads.

Example::

    from fluctlightdb import connect_embedded

    brain = connect_embedded("/data/agent", embedder="builtin")
    brain.experience("User prefers dark mode", context="settings")
    brain.activate("theme preference")   # semantic_vector computed for you
"""

from __future__ import annotations

import hashlib
import os
import tempfile
import urllib.request
from pathlib import Path
from typing import Any, Callable, Optional, Sequence, Union

__all__ = [
    "MODELS",
    "BuiltinEmbedder",
    "EmbeddingBrain",
    "fetch_model",
    "model_cache_dir",
    "resolve_embedder",
]

# Pinned revisions + sha256; keep in sync with crates/fluctlight-embed/src/models.rs.
MODELS: dict[str, dict[str, Any]] = {
    "potion-base-8M": {
        "repo": "minishlab/potion-base-8M",
        "revision": "bf8b056651a2c21b8d2565580b8569da283cab23",
        "tier": "resonance",
        "files": {
            "config.json": "2a6ac0e9aaa356a68a5688070db78fc3a464fefe85d2f06a1905ce3718687553",
            "tokenizer.json": "e67e803f624fb4d67dea1c730d06e1067e1b14d830e2c2202569e3ef0f70bb50",
            "model.safetensors": "f65d0f325faadc1e121c319e2faa41170d3fa07d8c89abd48ca5358d9a223de2",
        },
    },
    "all-MiniLM-L6-v2": {
        "repo": "sentence-transformers/all-MiniLM-L6-v2",
        "revision": "1110a243fdf4706b3f48f1d95db1a4f5529b4d41",
        "tier": "neural",
        "files": {
            "config.json": "953f9c0d463486b10a6871cc2fd59f223b2c70184f49815e7efbcab5d8908b41",
            "tokenizer.json": "be50c3628f2bf5bb5e3a7f17b1f74611b2561a3a27eeab05e5aa30f411572037",
            "model.safetensors": "53aa51172d142c89d9012cce15ae4d6cc0ca6895895114379cacb4fab128d9db",
        },
    },
}

_TIERS = ("static", "resonance", "lexical", "neural")


def model_cache_dir() -> Path:
    """Root of the local model cache (same resolution order as the Rust crate)."""
    env = os.environ.get("FLUCTLIGHT_MODEL_DIR")
    if env:
        return Path(env)
    xdg = os.environ.get("XDG_CACHE_HOME")
    if xdg:
        return Path(xdg) / "fluctlightdb" / "models"
    if os.name == "nt" and os.environ.get("LOCALAPPDATA"):
        return Path(os.environ["LOCALAPPDATA"]) / "fluctlightdb" / "models"
    return Path.home() / ".cache" / "fluctlightdb" / "models"


def _sha256(path: Path) -> str:
    h = hashlib.sha256()
    with open(path, "rb") as f:
        for chunk in iter(lambda: f.read(1 << 20), b""):
            h.update(chunk)
    return h.hexdigest()


def _offline() -> bool:
    return os.environ.get("FLUCTLIGHT_OFFLINE", "").lower() in ("1", "true", "yes")


def fetch_model(name: str = "potion-base-8M", *, download: bool = True) -> Path:
    """Return a verified local directory for a registry model, downloading if needed."""
    spec = MODELS.get(name)
    if spec is None:
        raise ValueError(f"unknown built-in model {name!r}; choose from {sorted(MODELS)}")
    dest = model_cache_dir() / name
    dest.mkdir(parents=True, exist_ok=True)
    for fname, sha in spec["files"].items():
        path = dest / fname
        if path.is_file() and _sha256(path) == sha:
            continue
        if not download or _offline():
            raise FileNotFoundError(
                f"{path} is missing or unverified and downloads are disabled "
                "(run fluctlight-embed fetch, or unset FLUCTLIGHT_OFFLINE)"
            )
        url = f"https://huggingface.co/{spec['repo']}/resolve/{spec['revision']}/{fname}"
        fd, tmp = tempfile.mkstemp(prefix=f".{fname}.", dir=str(dest))
        os.close(fd)
        try:
            with urllib.request.urlopen(url, timeout=60) as resp, open(tmp, "wb") as out:  # noqa: S310
                while True:
                    block = resp.read(1 << 20)
                    if not block:
                        break
                    out.write(block)
            got = _sha256(Path(tmp))
            if got != sha:
                raise RuntimeError(f"{fname}: sha256 mismatch (got {got}, want {sha})")
            os.replace(tmp, path)
        finally:
            if os.path.exists(tmp):
                os.unlink(tmp)
    return dest


def _native_class() -> Any:
    try:
        import fluctlightdb_native as native  # type: ignore[import-not-found]
    except ImportError as e:  # pragma: no cover - depends on install
        raise ImportError(
            'Built-in embedders need the native extension: pip install "fluctlightdb[native]"'
        ) from e
    cls = getattr(native, "BuiltinEmbedder", None)
    if cls is None:  # pragma: no cover - older wheel
        raise ImportError(
            "Installed fluctlightdb-native has no BuiltinEmbedder; upgrade fluctlightdb-native"
        )
    return cls


class BuiltinEmbedder:
    """Pure-Rust embedder running in-process.

    model: "potion-base-8M" (Tier 1, microseconds) or "all-MiniLM-L6-v2" (Tier 2,
    pure-Rust transformer). tier: "resonance" (default for Tier 1: static projection +
    identifier subspace), "static", "neural", or "lexical" (no weights, offline floor,
    not semantic). model_dir points at a local directory instead of the cache.
    """

    def __init__(
        self,
        model: str = "potion-base-8M",
        *,
        tier: Optional[str] = None,
        model_dir: Optional[Union[str, "os.PathLike[str]"]] = None,
        download: bool = True,
    ) -> None:
        if tier is None:
            tier = MODELS.get(model, {}).get("tier", "resonance")
        if tier not in _TIERS:
            raise ValueError(f"tier must be one of {_TIERS}, got {tier!r}")
        if tier == "lexical":
            directory = None
        elif model_dir is not None:
            directory = str(model_dir)
        else:
            directory = str(fetch_model(model, download=download))
        self.model = model
        self.tier = tier
        self._inner = _native_class()(directory, tier)

    @property
    def dim(self) -> int:
        return int(self._inner.dim)

    def encode(self, text: str) -> list[float]:
        return list(self._inner.embed(text))

    def encode_batch(self, texts: Sequence[str]) -> list[list[float]]:
        return [list(v) for v in self._inner.embed_batch(list(texts))]

    __call__ = encode

    def __repr__(self) -> str:
        return f"BuiltinEmbedder(model={self.model!r}, tier={self.tier!r}, dim={self.dim})"


EmbedFn = Callable[[str], Sequence[float]]


def resolve_embedder(embedder: Any) -> Optional[EmbedFn]:
    """Normalize embedder= values into a text -> vector callable (or None)."""
    if embedder is None or embedder is False:
        return None
    if embedder is True or embedder == "builtin":
        return BuiltinEmbedder()
    if embedder == "neural":
        return BuiltinEmbedder("all-MiniLM-L6-v2")
    if isinstance(embedder, str):
        return BuiltinEmbedder(embedder)
    encode = getattr(embedder, "encode", None)
    if callable(encode):
        return lambda text: encode(text)
    if callable(embedder):
        return embedder
    raise TypeError(
        "embedder must be None, 'builtin', a model name, an object with .encode, or a callable"
    )


def _as_list(vec: Any) -> list[float]:
    if hasattr(vec, "tolist"):
        vec = vec.tolist()
    vec = list(vec)
    if vec and isinstance(vec[0], (list, tuple)):
        vec = list(vec[0])
    return [float(x) for x in vec]


class EmbeddingBrain:
    """Wraps a brain so experience/wm_push/activate/recall get semantic_vector automatically.

    Every other attribute is forwarded unchanged. An explicit semantic_vector= always wins.
    """

    def __init__(self, brain: Any, embedder: EmbedFn) -> None:
        object.__setattr__(self, "_brain", brain)
        object.__setattr__(self, "embedder", embedder)

    def _vec(self, text: str) -> list[float]:
        return _as_list(self.embedder(text))

    def experience(self, content: str, *args: Any, **kwargs: Any) -> Any:
        if kwargs.get("semantic_vector") is None:
            kwargs["semantic_vector"] = self._vec(content)
        return self._brain.experience(content, *args, **kwargs)

    def activate(
        self,
        cue: str,
        semantic_vector: Optional[list[float]] = None,
        agent_id: Optional[str] = None,
        limit: Optional[int] = None,
    ) -> Any:
        if semantic_vector is None:
            semantic_vector = self._vec(cue)
        return self._brain.activate(cue, semantic_vector, agent_id, limit)

    def wm_push(self, content: str, *args: Any, **kwargs: Any) -> Any:
        if kwargs.get("semantic_vector") is None:
            kwargs["semantic_vector"] = self._vec(content)
        return self._brain.wm_push(content, *args, **kwargs)

    def recall(self, cue: str, *args: Any, **kwargs: Any) -> Any:
        if kwargs.get("semantic_vector") is None:
            kwargs["semantic_vector"] = self._vec(cue)
        return self._brain.recall(cue, *args, **kwargs)

    def __getattr__(self, name: str) -> Any:
        return getattr(self._brain, name)

    def __setattr__(self, name: str, value: Any) -> None:
        setattr(self._brain, name, value)

    def __repr__(self) -> str:
        return f"EmbeddingBrain({self._brain!r})"

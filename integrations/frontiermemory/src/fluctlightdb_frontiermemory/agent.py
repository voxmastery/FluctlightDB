"""Harbor adapter: ``fluctlightdb_frontiermemory.agent:FluctlightDream``.

Use with::

    frontier-memory generate-memory --corpus <corpus> \\
        --harness fluctlightdb_frontiermemory.agent:FluctlightDream -m <provider/model> -e modal

``install()`` runs while setup has internet: it creates a venv, installs
``fluctlightdb[native]>=0.5.25``, uploads this package, and pre-fetches the local
Rust embedder weights. ``run()`` executes the driver inside the sandbox, reading
``/evidence/inputs/`` and writing ``/memory/``. With no provider key, or with
``FLUCTLIGHT_FM_OFFLINE=1``, the driver runs the deterministic offline synthesizer.
"""

from __future__ import annotations

import json
import os
import shlex
from pathlib import Path
from typing import Any

from harbor.agents.installed.base import BaseInstalledAgent
from harbor.models.agent.context import AgentContext

REMOTE = "/opt/fluctlight-dream"
INPUTS = "/evidence/inputs"
MEMORY = "/memory"
FLUCTLIGHT_SPEC = "fluctlightdb[native]>=0.5.25"
AGENT_TIMEOUT_SEC = 21600  # FrontierMemory's 6 h memory-agent budget


class FluctlightDream(BaseInstalledAgent):
    """FluctlightDB consolidation harness for FrontierMemory memory generation."""

    @staticmethod
    def name() -> str:
        return "fluctlightdb-dream"

    def version(self) -> str | None:
        from . import __version__

        return __version__

    async def install(self, environment) -> None:
        await self.exec_as_root(
            environment,
            command=(
                "command -v python3 >/dev/null 2>&1 || (apt-get update && apt-get install -y python3 python3-venv python3-pip); "
                f"mkdir -p {REMOTE} {MEMORY} && python3 -m venv {REMOTE}/venv && "
                f"{REMOTE}/venv/bin/pip install --disable-pip-version-check -q '{FLUCTLIGHT_SPEC}'"
            ),
            timeout_sec=900,
        )
        pkg = Path(__file__).resolve().parent
        await self.exec_as_root(environment, command=f"mkdir -p {REMOTE}/pkg/fluctlightdb_frontiermemory")
        await environment.upload_dir(pkg, f"{REMOTE}/pkg/fluctlightdb_frontiermemory")
        # Fetch embedder weights now; the agent phase can only reach the model API.
        await self.exec_as_root(
            environment,
            command=(
                f"mkdir -p {REMOTE}/models && FLUCTLIGHT_MODEL_DIR={REMOTE}/models "
                f"{REMOTE}/venv/bin/python -c \"from fluctlightdb.embed import fetch_model; fetch_model('potion-base-8M')\" "
                f"|| echo 'embedder weights unavailable; driver falls back to lexical tier'"
            ),
            timeout_sec=600,
        )
        await self.exec_as_root(environment, command=f"chmod -R a+rX {REMOTE} && chmod a+rwx {MEMORY}")

    def _offline(self) -> bool:
        flag = self._get_env("FLUCTLIGHT_FM_OFFLINE") or os.environ.get("FLUCTLIGHT_FM_OFFLINE")
        if flag == "1":
            return True
        return not (self._get_env("OPENROUTER_API_KEY") or self._get_env("OPENAI_API_KEY"))

    async def run(self, instruction: str, environment, context: AgentContext) -> None:
        logs = str(self.environment_logs_dir)
        offline = self._offline()
        env: dict[str, str] = {
            "PYTHONPATH": f"{REMOTE}/pkg",
            "FLUCTLIGHT_MODEL_DIR": f"{REMOTE}/models",
            "FLUCTLIGHT_OFFLINE": "1",
            "HOME": "/tmp/fluctlight-home",
        }
        if offline:
            env["FLUCTLIGHT_FM_OFFLINE"] = "1"
        else:
            for key in ("OPENROUTER_API_KEY", "OPENAI_API_KEY", "FLUCTLIGHT_FM_BASE_URL"):
                val = self._get_env(key)
                if val:
                    env[key] = val
        model = self.model_name or ""
        cmd = [
            f"{REMOTE}/venv/bin/python", "-m", "fluctlightdb_frontiermemory.pipeline",
            "--inputs", INPUTS, "--memory", MEMORY,
            "--work", "/tmp/fluctlight-dream", "--logs", logs,
        ]
        if model:
            cmd += ["--model", model]
        if offline:
            cmd.append("--offline")
        failed = False
        try:
            await self.exec_as_agent(environment, command="mkdir -p /tmp/fluctlight-home && " + shlex.join(cmd), env=env, timeout_sec=AGENT_TIMEOUT_SEC)
        except BaseException:
            failed = True
            raise
        finally:
            self.logs_dir.mkdir(parents=True, exist_ok=True)
            try:
                await environment.download_file(f"{logs}/fluctlightdb-dream-result.json", self.logs_dir / "fluctlightdb-dream-result.json")
                self.populate_context_post_run(context)
            except Exception:
                if not failed:
                    raise
                self.logger.warning("Could not collect FluctlightDB dream metadata", exc_info=True)

    def populate_context_post_run(self, context: AgentContext) -> None:
        path = self.logs_dir / "fluctlightdb-dream-result.json"
        if not path.is_file():
            return
        result: dict[str, Any] = json.loads(path.read_text())
        usage = result.get("usage") or {}
        context.n_input_tokens = int(usage.get("input_tokens") or 0)
        context.n_cache_tokens = int(usage.get("cached_tokens") or 0)
        context.n_output_tokens = int(usage.get("output_tokens") or 0)
        if usage.get("cost_usd") is not None:
            try:
                context.cost_usd = float(usage["cost_usd"])
            except Exception:
                pass
        context.metadata = {**(context.metadata or {}), "fluctlightdb_dream": result}

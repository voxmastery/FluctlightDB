"""FluctlightDB Swarm Bus v2: single-host coordination bus for parallel coding agents.

The hot path is the Rust daemon ``swarm-busd`` (crates/fluctlight-swarm) on a Unix socket.
This package holds the Python pieces:

* :mod:`.client` - ``Bus`` (persistent socket client), ``V2Decoder``, ``frame_v1`` / ``frame_v2``
* :mod:`.cli` - full CLI, installed as ``fluctlight-swarm-bus``
* :mod:`.sidecar` - persistence sidecar that writes every bus message into a FluctlightDB brain
  (needs ``fluctlightdb[native]``), installed as ``fluctlight-swarm-sidecar``

See docs/SWARM_BUS.md. Unix (Linux/macOS) only.
"""

from .client import CODE_KIND, KIND_CODE, Bus, BusError, V2Decoder, b36, frame_v1, frame_v2

__all__ = ["Bus", "BusError", "V2Decoder", "KIND_CODE", "CODE_KIND", "b36", "frame_v1", "frame_v2"]

import os
import sys
from pathlib import Path

import pytest

os.environ.setdefault("FLUCTLIGHT_OFFLINE", "1")
HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE / "fixtures"))

SMOKE_CORPUS = Path(os.environ.get("FRONTIERMEMORY_SMOKE_CORPUS", "/tmp/frontiermemory-spec/frontiermemory/smoke/corpus"))


@pytest.fixture(scope="session")
def synthetic_inputs(tmp_path_factory):
    from make_fixtures import build

    return build(tmp_path_factory.mktemp("synthetic"))

# FluctlightDB MCP server (stdio) image for the MCP Registry.
#
# This is NOT the root Dockerfile. The root image (ghcr.io/voxmastery/fluctlightdb)
# runs the Rust HTTP server `fluctlight serve`, which does not speak MCP, so it
# must not carry the io.modelcontextprotocol.server.name label. This image runs
# the Python MCP server from the released PyPI package over stdio.
#
# Build (from repo root):
#   docker build -f docker/mcp/Dockerfile --build-arg FLUCTLIGHTDB_VERSION=<released version> \
#     -t ghcr.io/voxmastery/fluctlightdb-mcp:<released version> .
# Run (stdio; the client keeps stdin open):
#   docker run -i --rm -v fluctlight-mcp:/data ghcr.io/voxmastery/fluctlightdb-mcp:<version>
FROM python:3.12-slim-bookworm

ARG FLUCTLIGHTDB_VERSION=0.5.24

LABEL io.modelcontextprotocol.server.name="io.github.voxmastery/fluctlightdb" \
      org.opencontainers.image.title="FluctlightDB MCP server" \
      org.opencontainers.image.description="FluctlightDB memory tools over MCP stdio" \
      org.opencontainers.image.source="https://github.com/voxmastery/FluctlightDB" \
      org.opencontainers.image.licenses="MIT OR Apache-2.0"

# fluctlightdb-native ships manylinux_2_34 wheels; bookworm has glibc 2.36.
RUN pip install --no-cache-dir "fluctlightdb[native,mcp]==${FLUCTLIGHTDB_VERSION}" \
    && useradd --create-home --uid 10001 fluctlight \
    && mkdir -p /data && chown fluctlight:fluctlight /data

USER fluctlight
ENV FLUCTLIGHT_BRAIN_PATH=/data/brain \
    PYTHONUNBUFFERED=1
VOLUME ["/data"]

# `python -m fluctlightdb.mcp_server` works on 0.5.22 and later; releases that
# include the `fluctlightdb` console command can use ["fluctlightdb", "mcp"].
ENTRYPOINT ["python", "-m", "fluctlightdb.mcp_server"]

"""``fluctlightdb studio``: open the local Studio (Living Brain viewer) on a brain.

Studio is the single-page viewer that ``fluctlight serve`` already ships at ``/``.
This command resolves one pinned ``fluctlight`` binary, checks the brain path,
and runs ``fluctlight serve --path BRAIN --addr HOST:PORT`` in the foreground.
"""

from __future__ import annotations

import argparse
import os
import shlex
import subprocess
import sys
from pathlib import Path
from typing import Optional, Sequence

DEFAULT_HOST = "127.0.0.1"
DEFAULT_PORT = 8792


class StudioError(Exception):
    """Bad arguments or environment; reported with exit code 2."""


def _port(value: str) -> int:
    try:
        port = int(value)
    except ValueError:
        raise argparse.ArgumentTypeError(f"invalid port {value!r}") from None
    if not 1 <= port <= 65535:
        raise argparse.ArgumentTypeError(f"port must be 1-65535, got {port}")
    return port


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(
        prog="fluctlightdb studio",
        description="Serve the local Studio (Living Brain viewer) for one brain directory.",
    )
    parser.add_argument(
        "--brain",
        default=os.environ.get("FLUCTLIGHT_BRAIN_PATH"),
        help="brain directory (default: $FLUCTLIGHT_BRAIN_PATH)",
    )
    parser.add_argument("--host", default=DEFAULT_HOST, help=f"bind host (default {DEFAULT_HOST})")
    parser.add_argument("--port", type=_port, default=DEFAULT_PORT, help=f"bind port (default {DEFAULT_PORT})")
    parser.add_argument(
        "--bin",
        default=None,
        help="fluctlight binary (default: $FLUCTLIGHT_BIN, then repo target/, then PATH)",
    )
    parser.add_argument(
        "--read-only",
        action="store_true",
        help="pass --read-only to serve (HTTP writes rejected; the brain is still opened by the server)",
    )
    parser.add_argument("--dry-run", action="store_true", help="print the serve command and exit")
    return parser


def format_addr(host: str, port: int) -> str:
    if ":" in host and not host.startswith("["):
        return f"[{host}]:{port}"
    return f"{host}:{port}"


def resolve_binary(explicit: Optional[str]) -> str:
    from .worker import _default_fluctlight_bin

    candidate = explicit or _default_fluctlight_bin()
    path = Path(candidate)
    if path.parent == Path(".") and not candidate.startswith("."):
        import shutil

        found = shutil.which(candidate)
        if not found:
            raise StudioError(
                f"fluctlight binary not found ({candidate!r}); build it with "
                "`cargo build -p fluctlight-cli` and set FLUCTLIGHT_BIN or pass --bin"
            )
        return found
    if not path.is_file() or not os.access(path, os.X_OK):
        raise StudioError(f"fluctlight binary is not an executable file: {path}")
    # Absolute, so Popen runs this file instead of searching PATH for its bare name.
    return str(path.absolute())


def build_command(args: argparse.Namespace) -> list[str]:
    if not args.brain:
        raise StudioError("no brain given: pass --brain DIR or set FLUCTLIGHT_BRAIN_PATH")
    brain = Path(args.brain).expanduser()
    if not brain.exists():
        raise StudioError(f"brain path does not exist: {brain}")
    if not brain.is_dir():
        raise StudioError(f"brain path is not a directory: {brain}")
    binary = resolve_binary(args.bin or os.environ.get("FLUCTLIGHT_BIN"))
    cmd = [binary, "serve", "--path", str(brain.resolve()), "--addr", format_addr(args.host, args.port)]
    if args.read_only:
        cmd.append("--read-only")
    return cmd


_LOOPBACK = ("127.0.0.1", "localhost", "::1")


def build_env_overrides(host: str, environ: Optional[dict] = None) -> dict[str, str]:
    """Env for the child serve process.

    ``fluctlight serve`` defaults to production mode, which refuses to start
    without authentication. Studio on a loopback address is a local developer
    tool, so it runs serve in development mode unless the caller already chose
    a mode. Non-loopback binds keep serve's production checks.
    """
    env = os.environ if environ is None else environ
    if host.strip("[]") in _LOOPBACK and "FLUCTLIGHT_SERVER_MODE" not in env:
        return {"FLUCTLIGHT_SERVER_MODE": "development"}
    return {}


def studio_url(host: str, port: int) -> str:
    shown = "127.0.0.1" if host in ("0.0.0.0", "") else host
    if ":" in shown and not shown.startswith("["):
        shown = f"[{shown}]"
    return f"http://{shown}:{port}/"


def main(argv: Optional[Sequence[str]] = None) -> int:
    parser = build_parser()
    args = parser.parse_args(list(argv) if argv is not None else None)
    try:
        cmd = build_command(args)
    except StudioError as exc:
        sys.stderr.write(f"fluctlightdb studio: {exc}\n")
        return 2
    overrides = build_env_overrides(args.host)
    if args.dry_run:
        prefix = "".join(f"{k}={shlex.quote(v)} " for k, v in overrides.items())
        sys.stdout.write(prefix + shlex.join(cmd) + "\n")
        return 0
    sys.stderr.write(f"fluctlightdb studio: {studio_url(args.host, args.port)} (Ctrl-C to stop)\n")
    sys.stderr.flush()
    return _run_forwarding_signals(cmd, {**os.environ, **overrides})


def _run_forwarding_signals(cmd: list[str], env: Optional[dict] = None) -> int:
    """Run ``cmd`` in the foreground; SIGTERM/SIGHUP/Ctrl-C stop the server too."""
    import signal

    proc = subprocess.Popen(cmd, env=env)

    def _forward(signum: int, _frame: object) -> None:
        if proc.poll() is None:
            proc.send_signal(signum)

    previous = {}
    for name in ("SIGTERM", "SIGHUP"):
        sig = getattr(signal, name, None)
        if sig is not None:
            previous[sig] = signal.signal(sig, _forward)
    try:
        while True:
            try:
                return proc.wait()
            except KeyboardInterrupt:
                _forward(signal.SIGINT, None)
    finally:
        for sig, handler in previous.items():
            signal.signal(sig, handler)


if __name__ == "__main__":
    raise SystemExit(main())

"""Tests for the Swarm Bus v2 Python client, CLI and persistence sidecar.

Unit tests (framing, escaping, v2 decoding) run everywhere. The integration tests need the
Rust daemon: set SWARM_BUSD_BIN or put ``swarm-busd`` on PATH (``cargo build -p fluctlight-swarm``).
The sidecar test also needs fluctlightdb-native. Swarm Bus is Unix only, so the socket tests
are skipped on Windows.
"""

from __future__ import annotations

import json
import os
import shutil
import socket
import subprocess
import sys
import tempfile
import time
import unittest
import urllib.request

from fluctlightdb.swarm_bus import Bus, BusError, V2Decoder, b36, frame_v1, frame_v2
from fluctlightdb.swarm_bus.client import esc2, q1

HAS_UNIX = True  # Linux/macOS: Unix sockets; Windows port: 127.0.0.1 TCP, address in bus.sock


def _busd_bin() -> str | None:
    p = os.environ.get("SWARM_BUSD_BIN")
    if p and os.path.isfile(p):
        return os.path.abspath(p)
    return shutil.which("swarm-busd")


def _has_native() -> bool:
    try:
        import fluctlightdb_native  # noqa: F401
    except ImportError:
        return False
    return True


def _free_port() -> int:
    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


def _wait(cond, timeout=20.0, step=0.05) -> bool:
    t0 = time.time()
    while time.time() - t0 < timeout:
        if cond():
            return True
        time.sleep(step)
    return False


class FramingTests(unittest.TestCase):
    def test_b36(self):
        self.assertEqual([b36(n) for n in (0, 9, 10, 35, 36, 1295)], ["0", "9", "a", "z", "10", "zz"])

    def test_frame_v1_escapes_delimiters(self):
        f = frame_v1("terminal-a", "a|b;c=d>e\nf", to="terminal-b", kind="decision", topic="ci", files=["x.rs"])
        self.assertEqual(f, "terminal-a>terminal-b|D|ci|m=a%7Cb%3Bc%3Dd%3Ee%0Af;f=x.rs")
        self.assertEqual(q1("100%"), "100%25")

    def test_frame_v2(self):
        self.assertEqual(frame_v2("gzip or zstd?", to="terminal-b", kind="question", topic="packs"), "Q>terminal-b #packs gzip or zstd?")
        self.assertEqual(frame_v2("yes", ref=111), "S ^33 yes")
        self.assertEqual(frame_v2("hi", to="all", kind="lock", files=["a b.rs", "c,d.rs"]), "L>* +a%20b.rs,c%2Cd.rs hi")
        self.assertEqual(esc2("#tag $5 a\\b\nc"), "\\#tag \\$5 a\\\\b\\nc")

    def test_decoder_dictionary_threads_and_strings(self):
        d = V2Decoder()
        dump = "\n".join([
            "@D @a=terminal-a @b=terminal-b #0=packs $3=crates/cli/src/pack.rs",
            "1 aQ>b #0 gzip or zstd for swarm.fluct?",
            "2 b ^1 zstd, see $3",
        ])
        recs = d.decode(dump)
        self.assertEqual(len(recs), 2)
        self.assertEqual(recs[0]["from"], "terminal-a")
        self.assertEqual(recs[0]["to"], "terminal-b")
        self.assertEqual(recs[0]["kind"], "question")
        self.assertEqual(recs[0]["topic"], "packs")
        self.assertEqual(recs[1]["from"], "terminal-b")
        self.assertEqual(recs[1]["topic"], "packs")
        self.assertIn("crates/cli/src/pack.rs", recs[1]["message"])

    def test_bus_error_status(self):
        self.assertEqual(BusError("!413 line too long").status, 413)


class ClientEdgeTests(unittest.TestCase):
    def test_file_path_encoding_is_reversible(self):
        d = V2Decoder()
        frame = frame_v2("taking both", kind="lock", files=["report%20final.txt", "a\\nb.rs", "x y,z$.rs"])
        files_tok = frame.split(" ")[1]
        recs = d.decode("@D @a=terminal-a\n1 aL " + files_tok + " taking both")
        self.assertEqual(recs[0]["files"], ["report%20final.txt", "a\\nb.rs", "x y,z$.rs"])

    @unittest.skipUnless(HAS_UNIX, "Swarm Bus needs Unix domain sockets")
    def test_socket_closed_before_terminator_raises(self):
        import threading

        root = tempfile.mkdtemp(prefix="fl-swarm-eof-")
        path = os.path.join(root, "bus.sock")
        if sys.platform != "win32":
            srv = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
            srv.bind(path)
        else:  # Windows port: a TCP listener on 127.0.0.1, its address written into bus.sock
            srv = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
            srv.bind(("127.0.0.1", 0))
            with open(path, "w") as fh:
                fh.write("127.0.0.1:%d" % srv.getsockname()[1])
        srv.listen(1)

        def serve():
            conn, _ = srv.accept()
            conn.recv(1024)
            conn.sendall(b"ok 1\n")  # partial reply, no "." terminator
            conn.close()

        t = threading.Thread(target=serve, daemon=True)
        t.start()
        try:
            b = Bus(sock=path, load_dict=False)
            with self.assertRaises(ConnectionError):
                b.raw("post terminal-a S hi")
            b.close()
        finally:
            srv.close()
            shutil.rmtree(root, ignore_errors=True)

@unittest.skipUnless(HAS_UNIX, "Swarm Bus needs Unix domain sockets")
@unittest.skipUnless(_busd_bin(), "swarm-busd not built (set SWARM_BUSD_BIN)")
class DaemonIntegrationTests(unittest.TestCase):
    def setUp(self):
        self.root = tempfile.mkdtemp(prefix="fl-swarm-py-")
        self.sock = os.path.join(self.root, "bus.sock")
        self.env = dict(os.environ, SWARM_ROOT=self.root, SWARM_BUS_SOCK=self.sock)
        self.busd = subprocess.Popen([_busd_bin()], env=self.env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        self.assertTrue(_wait(lambda: os.path.exists(self.sock)), "bus.sock never appeared")

    def tearDown(self):
        self.busd.terminate()
        self.busd.wait(timeout=10)
        shutil.rmtree(self.root, ignore_errors=True)

    def test_client_v1_and_v2_round_trip(self):
        with Bus("terminal-a", sock=self.sock) as a, Bus("terminal-b", sock=self.sock) as b:
            self.assertTrue(a.health().startswith("ok "))
            seqs, _ = a.converse(frame_v2("gzip or zstd for swarm.fluct?", to="terminal-b", kind="question", topic="packs"))
            self.assertEqual(len(seqs), 1)
            _, dump = b.converse(frame_v2("zstd", ref=seqs[0]))
            recs = b.decoder.decode(dump)
            self.assertEqual([r["from"] for r in recs], ["terminal-a"])
            self.assertEqual(recs[0]["topic"], "packs")
            reply = a.decoder.decode(a.unread())
            self.assertEqual(reply[0]["message"], "zstd")
            self.assertEqual(reply[0]["topic"], "packs")
            a.post("terminal-a", "pack manifest: sha256 per file", to="terminal-b", kind="contract", topic="packs")
            self.assertTrue(any("sha256 per file" in line for line in b.inbox("terminal-b")))
            self.assertTrue(any("manifest" in line for line in b.recall("pack manifest")))
            with self.assertRaises(BusError):
                a.req("bogus op")
        # a reopened client must still expand codes the daemon already sent this agent
        with Bus("terminal-b", sock=self.sock) as b2:
            b2.say(frame_v2("ping", to="terminal-a"))
        with Bus("terminal-a", sock=self.sock) as a2:
            recs = a2.decoder.decode(a2.unread())
            self.assertEqual(recs[-1]["from"], "terminal-b")
            self.assertEqual(recs[-1]["message"], "ping")

    def test_cli_against_daemon(self):
        env = dict(self.env, SWARM_AGENT="terminal-c")
        cli = [sys.executable, "-m", "fluctlightdb.swarm_bus.cli"]
        out = subprocess.run(cli + ["converse", "B #ci release build fails"], env=env, capture_output=True, text=True, timeout=30)
        self.assertEqual(out.returncode, 0, out.stderr)
        self.assertTrue(out.stdout.startswith("ok "), out.stdout)
        out = subprocess.run(cli + ["find", "release", "build"], env=dict(env, SWARM_AGENT="terminal-d"), capture_output=True, text=True, timeout=30)
        self.assertEqual(out.returncode, 0, out.stderr)
        self.assertIn("release build fails", out.stdout)


@unittest.skipUnless(HAS_UNIX, "Swarm Bus needs Unix domain sockets")
@unittest.skipUnless(_busd_bin(), "swarm-busd not built (set SWARM_BUSD_BIN)")
@unittest.skipUnless(_has_native(), "sidecar needs fluctlightdb-native")
class SidecarIntegrationTests(unittest.TestCase):
    def setUp(self):
        self.root = tempfile.mkdtemp(prefix="fl-swarm-side-")
        self.sock = os.path.join(self.root, "bus.sock")
        self.port = _free_port()
        self.env = dict(os.environ, SWARM_ROOT=self.root, SWARM_BUS_SOCK=self.sock, SWARM_PORT=str(self.port))
        self.busd = subprocess.Popen([_busd_bin()], env=self.env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        self.assertTrue(_wait(lambda: os.path.exists(self.sock)))
        self.log = open(os.path.join(self.root, "sidecar.log"), "w")
        self.side = subprocess.Popen([sys.executable, "-m", "fluctlightdb.swarm_bus.sidecar"], env=self.env, stdout=self.log, stderr=subprocess.STDOUT)
        self.assertTrue(_wait(self._http_up, timeout=60), self._log())

    def _http_up(self) -> bool:
        if sys.platform != "win32":
            return os.path.exists(os.path.join(self.root, "bus.http.sock"))
        try:  # Windows port: no bus.http.sock, the HTTP API on 127.0.0.1 is the readiness signal
            with urllib.request.urlopen("http://127.0.0.1:%d/health" % self.port, timeout=2) as r:
                return r.status == 200
        except OSError:
            return False

    def tearDown(self):
        for p in (self.side, self.busd):
            p.terminate()
            try:
                p.wait(timeout=30)
            except subprocess.TimeoutExpired:
                p.kill()
        self.log.close()
        shutil.rmtree(self.root, ignore_errors=True)

    def _log(self) -> str:
        self.log.flush()
        with open(os.path.join(self.root, "sidecar.log")) as fh:
            return fh.read()[-2000:]

    def _persisted(self) -> list[str]:
        p = os.path.join(self.root, "persist.map")
        if not os.path.exists(p):
            return []
        with open(p) as fh:
            return [line for line in fh.read().splitlines() if line.strip()]

    def test_messages_reach_the_brain(self):
        texts = [
            "pack manifest stores a sha256 per file",
            "release build fails in pack_manifest on windows",
            "adapters crate exposes a langgraph checkpointer",
        ]
        with Bus("terminal-a", sock=self.sock) as a:
            for t in texts:
                a.say(frame_v2(t, kind="decision", topic="packs"))
        self.assertTrue(_wait(lambda: len(self._persisted()) >= len(texts), timeout=60), self._log())
        statuses = [line.split("\t")[3] for line in self._persisted()]
        self.assertTrue(all(s in ("ok", "salted", "dedup") for s in statuses), statuses)
        with urllib.request.urlopen("http://127.0.0.1:%d/health" % self.port, timeout=30) as r:
            self.assertEqual(r.status, 200)
        req = urllib.request.Request(
            "http://127.0.0.1:%d/recall" % self.port,
            data=json.dumps({"query": "sha256 pack manifest", "limit": 5, "deep": True}).encode(),
            headers={"Content-Type": "application/json"},
            method="POST",
        )
        with urllib.request.urlopen(req, timeout=60) as r:
            body = r.read().decode()
        self.assertIn("sha256", body)


    def _start_pair(self):
        self.busd = subprocess.Popen([_busd_bin()], env=self.env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        self.assertTrue(_wait(lambda: os.path.exists(self.sock)))
        self.side = subprocess.Popen([sys.executable, "-m", "fluctlightdb.swarm_bus.sidecar"], env=self.env, stdout=self.log, stderr=subprocess.STDOUT)
        self.assertTrue(_wait(self._http_up, timeout=60), self._log())

    def _touch(self, name: str) -> None:
        with open(os.path.join(self.root, name), "w") as fh:
            fh.write("stop\n")

    def test_stop_files_shut_down_cleanly_and_state_survives_restart(self):
        # swarm-bus-stop.ps1 stops both processes by creating <root>/sidecar.stop and <root>/busd.stop.
        # The stop files are honored on every platform, so this runs on Linux CI too.
        text = "stop files persist the journal and the brain across a restart"
        with Bus("terminal-a", sock=self.sock) as a:
            a.say(frame_v2(text, kind="decision", topic="stopfiles"))
        self.assertTrue(_wait(lambda: len(self._persisted()) >= 1, timeout=60), self._log())
        before = self._persisted()

        self._touch("sidecar.stop")
        self.assertEqual(self.side.wait(timeout=60), 0, self._log())
        self._touch("busd.stop")
        self.assertEqual(self.busd.wait(timeout=30), 0)
        for name in ("sidecar.stop", "busd.stop", "bus.sock"):
            self.assertFalse(os.path.exists(os.path.join(self.root, name)), "%s left behind" % name)

        self._start_pair()
        self.assertEqual(self._persisted()[: len(before)], before)
        with Bus("terminal-b", sock=self.sock) as b:
            b.say(frame_v2("after the restart the bus still answers", kind="status", topic="stopfiles"))
        req = urllib.request.Request(
            "http://127.0.0.1:%d/recall" % self.port,
            data=json.dumps({"query": "stop files journal brain restart", "limit": 5, "deep": True}).encode(),
            headers={"Content-Type": "application/json"},
            method="POST",
        )
        with urllib.request.urlopen(req, timeout=60) as r:
            body = r.read().decode()
        self.assertIn("across a restart", body)


if __name__ == "__main__":
    unittest.main()

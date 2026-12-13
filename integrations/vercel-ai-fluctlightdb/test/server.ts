/**
 * Starts a real `fluctlight serve` on a temp brain for the tests.
 *
 * Binary: FLUCTLIGHT_BIN, else $CARGO_TARGET_DIR/release/fluctlight, else
 * ../../target/release/fluctlight. Build it with `cargo build --release -p fluctlight-cli`.
 */
import { spawn, type ChildProcess } from "node:child_process";
import { existsSync, mkdtempSync, rmSync } from "node:fs";
import { createServer } from "node:net";
import { tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

export function findBinary(): string | null {
  const here = dirname(fileURLToPath(import.meta.url));
  const candidates = [
    process.env.FLUCTLIGHT_BIN,
    process.env.CARGO_TARGET_DIR && join(process.env.CARGO_TARGET_DIR, "release", "fluctlight"),
    resolve(here, "../../../target/release/fluctlight"),
  ];
  for (const c of candidates) if (c && existsSync(c)) return c;
  return null;
}

async function freePort(): Promise<number> {
  return await new Promise((ok, fail) => {
    const srv = createServer();
    srv.once("error", fail);
    srv.listen(0, "127.0.0.1", () => {
      const addr = srv.address();
      const port = typeof addr === "object" && addr ? addr.port : 0;
      srv.close(() => ok(port));
    });
  });
}

export interface RunningServer {
  baseUrl: string;
  apiKey: string;
  stop(): Promise<void>;
}

export async function startServer(bin: string): Promise<RunningServer> {
  const dir = mkdtempSync(join(tmpdir(), "fluct-vercel-ai-"));
  const port = await freePort();
  const apiKey = `test-${Math.random().toString(36).slice(2)}`;
  const child: ChildProcess = spawn(bin, ["serve", "--path", join(dir, "brain"), "--addr", `127.0.0.1:${port}`], {
    env: { ...process.env, FLUCTLIGHT_API_KEYS: `default:${apiKey}:admin` },
    stdio: ["ignore", "ignore", "pipe"],
  });
  let stderr = "";
  child.stderr?.on("data", (d) => (stderr += String(d)));
  const baseUrl = `http://127.0.0.1:${port}`;
  const deadline = Date.now() + 30_000;
  for (;;) {
    if (child.exitCode !== null) throw new Error(`fluctlight serve exited early: ${stderr}`);
    try {
      const res = await fetch(`${baseUrl}/api/v1/health`);
      if (res.ok) break;
    } catch {
      // not listening yet
    }
    if (Date.now() > deadline) {
      child.kill("SIGKILL");
      throw new Error(`fluctlight serve did not become healthy: ${stderr}`);
    }
    await new Promise((r) => setTimeout(r, 100));
  }
  return {
    baseUrl,
    apiKey,
    async stop() {
      if (child.exitCode === null) {
        const exited = new Promise((r) => child.once("exit", r));
        child.kill("SIGTERM");
        const timer = setTimeout(() => child.kill("SIGKILL"), 5_000);
        await exited;
        clearTimeout(timer);
      }
      rmSync(dir, { recursive: true, force: true });
    },
  };
}

# `fluctlightdb studio`

Opens the local Studio, the Living Brain viewer that `fluctlight serve` ships at
`/`, for one brain directory.

```bash
export FLUCTLIGHT_BIN=/path/to/target/release/fluctlight   # pin one binary
fluctlightdb studio --brain ./my-brain                       # http://127.0.0.1:8792/
fluctlightdb studio --brain ./my-brain --host 127.0.0.1 --port 9000
fluctlightdb studio --brain ./my-brain --dry-run             # print the command only
```

It runs `fluctlight serve --path <brain> --addr <host>:<port>` in the
foreground; Ctrl-C, SIGTERM and SIGHUP stop the server too.

| Flag | Default | Meaning |
|------|---------|---------|
| `--brain DIR` | `$FLUCTLIGHT_BRAIN_PATH` | brain directory; must exist |
| `--host H` | `127.0.0.1` | bind host (IPv6 literals are bracketed) |
| `--port P` | `8792` | bind port, 1-65535 |
| `--bin PATH` | `$FLUCTLIGHT_BIN`, then the repo's `target/release` / `target/debug`, then `PATH` | `fluctlight` binary |
| `--read-only` | off | pass `--read-only` to serve: write endpoints are rejected |
| `--dry-run` | off | print the command and exit |

A missing or non-directory brain path, a missing binary, or a bad port exits
with status `2` and a one-line message.

## Server mode

`fluctlight serve` defaults to production mode, which refuses to start without
authentication. For loopback hosts (`127.0.0.1`, `localhost`, `::1`) Studio sets
`FLUCTLIGHT_SERVER_MODE=development` for the server unless you already set
`FLUCTLIGHT_SERVER_MODE`. Any other host keeps serve's production checks, so a
public bind still needs `FLUCTLIGHT_REQUIRE_AUTH` / `FLUCTLIGHT_API_KEYS`.

`fluctlight serve` opens the brain for exclusive use while it runs, with or
without `--read-only`. Do not point Studio at a brain another server or agent
process has open; pack it (`fluctlightdb pack`) and open the unpacked copy instead.

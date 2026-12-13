# `.fluct` Brain Packs

A Brain Pack is one file that holds a whole brain directory, so a brain can be
copied, attached to a ticket, or archived without tar incantations. Unpacking
checks the size and sha256 of every file before anything lands at the destination.

Requires only the base package (`pip install fluctlightdb`); the native engine is
not needed to pack or unpack.

## CLI

```bash
# write ./my-brain.fluct (default name: <brain dir name>.fluct)
fluctlightdb pack --brain ./my-brain -o my-brain.fluct

# check every sha256 without extracting
fluctlightdb unpack my-brain.fluct --verify-only

# print the manifest (no content check)
fluctlightdb unpack my-brain.fluct --manifest

# verify and extract into an absent or empty directory
fluctlightdb unpack my-brain.fluct --dest ./restored-brain
```

`--json` prints the manifest instead of the one-line summary. `pack --force`
overwrites an existing output file. `--brain` defaults to `$FLUCTLIGHT_BRAIN_PATH`.

Exit codes: `0` success, `1` the pack or brain was refused (tampered, unsafe path,
missing brain, destination not empty), `2` usage error.

## Python

```python
from fluctlightdb.packs import PackError, pack_brain, read_manifest, unpack_pack, verify_pack

manifest = pack_brain("./my-brain", "my-brain.fluct")
verify_pack("my-brain.fluct")              # raises PackError on any mismatch
unpack_pack("my-brain.fluct", "./restored")
```

The MCP server exposes the same operations as the `pack` and `unpack` tools
(see the MCP section of [INTEGRATIONS.md](INTEGRATIONS.md)).

## Format (format_version 1)

A gzip-compressed tar archive:

1. first member `manifest.json`
2. then one member `brain/<relpath>` per file, in manifest order

```json
{
  "format": "fluct-pack",
  "format_version": 1,
  "created_at": "2026-12-13T13:18:58Z",
  "engine": {"name": "fluctlightdb", "version": "0.5.24", "native_version": "0.5.24"},
  "brain_name": "my-brain",
  "file_count": 44,
  "total_size": 66378,
  "files": [
    {"path": "CURRENT", "size": 25, "sha256": "<64 hex chars>"}
  ]
}
```

- `files` is sorted by `path`; paths are relative POSIX paths.
- `engine.version` is the `fluctlightdb` package that wrote the pack;
  `native_version` is the installed `fluctlightdb-native`, or `null`.
- Lock files (`.brain.lock`, `*.lock`) are host-local and never packed.
- Members carry `mtime=0`, `uid/gid=0`, mode `0600`.

## What unpack refuses

`unpack` (and `verify_pack`) fail with `PackError` and leave nothing at the
destination when:

- any file's size or sha256 differs from the manifest
- a member is missing, duplicated, or not listed in the manifest
- a member lies outside `brain/`
- a path is absolute, contains `..`, `.`, an empty segment, a backslash, or a drive prefix
- a member is a symlink, hard link, directory entry, or device
- `format` is not `fluct-pack` or `format_version` is not `1`
- `file_count` / `total_size` disagree with `files`
- the archive is truncated or not gzip/tar
- the destination exists and is not empty

Extraction goes to a private staging directory next to the destination, which
is renamed into place only after every file verified.

## Packing a live brain

`pack` does not take the brain write lock, so it can run next to a live
`fluctlight serve`. Each file is hashed once for the manifest and again while
it is archived; if a file changed between the two reads, `pack` fails with
`brain changed during pack` rather than writing a torn pack. Retry, or pack
from a quiet moment (for example after a checkpoint).

## Snapshots and diffs

To keep a history of brain states and diff them (memories and files), see
[FLUCT_GIT.md](FLUCT_GIT.md).

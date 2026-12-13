# `fluctlight-git`: snapshots, log and diff for brains

`fluctlight-git` records brain states in a content-addressed store and compares
them. Operands to `diff` can be snapshots, `.fluct` packs ([BRAIN_PACKS.md](BRAIN_PACKS.md))
or live brain directories.

Installed with the Python package (`pip install fluctlightdb`; memory-level diffs
need `fluctlightdb[native]`). Also runnable as `python -m fluctlightdb.fluct_git`.

## Commands

```bash
export FLUCTLIGHT_GIT_DIR=~/.fluct-git      # or --store DIR; default ./.fluct-git

fluctlight-git snapshot --brain ./my-brain -m "before migration"
fluctlight-git log                           # newest first; -n N, --json
fluctlight-git diff HEAD~1 HEAD              # two snapshots
fluctlight-git diff HEAD~1                   # second operand defaults to HEAD
fluctlight-git diff old.fluct ./my-brain     # pack vs live brain
fluctlight-git diff 3f2a9c1e HEAD --json
fluctlight-git restore HEAD~1 --dest ./my-brain-yesterday
```

Refs: `HEAD`, `HEAD~N`, a full snapshot id, or a unique prefix of at least 4 hex characters.

A `snapshot` of a brain identical to `HEAD` (same files and same memories) does
not create a new snapshot.

Example `diff` output:

```
diff a46bfd088752 -> 612a419a6244
memories: +1 -0 ~0
  + 2fe4cf55-0f76-412f-b04a-e8b917496c8d  Bob owns the billing service
files: +21 -0 ~2
  + generations/gen-00000000000000000003/hippocampus.seg (3624 B)
  ~ CURRENT (25 -> 25 B)
```

Memories are matched by engram id. A memory is `changed` when its content,
context, salience or core flag differs. When one side is not an engine brain
(no `CURRENT` file) or `fluctlightdb-native` is not installed, only files are
compared and the output says so.

Exit codes: `0` success, `1` unknown ref / corrupted store / refused pack, `2` usage error.

## Store layout

```
<store>/
  HEAD                                  latest snapshot id
  objects/<sha256[:2]>/<sha256[2:]>     file contents and memory lists
  snapshots/<id>.json                   snapshot records
```

- File contents are stored once per distinct sha256, so unchanged segments across
  snapshots take no extra space.
- A snapshot record holds `parent`, `created_at`, `message`, `source`, `engine`,
  `file_count`, `total_size`, `memory_count`, `memories` (object id or `null`)
  and `files` (`path`, `size`, `sha256`). Its id is the sha256 of the record's
  canonical JSON, so editing a record is detected on load.
- Objects are re-hashed on read; `restore` fails on a corrupted object and leaves
  nothing at the destination.

## Effect on the brain

Memories are read from a private temporary copy of the brain's files, not from
the brain directory itself, because opening a brain (even read-only) can write
sidecar files. `snapshot` and `diff` therefore only read the brain directory.
Lock files are skipped as in packs.

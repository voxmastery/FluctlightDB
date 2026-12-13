# On-disk format

A brain stored at `PATH` is a directory. Everything the store writes lives inside it, plus
the lock file beside it:

```
PATH.lock                      advisory lock (empty)
PATH/
  CURRENT                      name of the active generation
  generations/gen-<N>/         one sealed checkpoint per generation (newest few are kept)
    manifest.json
    brain.flp                  format_version 5 (default for new checkpoints)
    *.seg                      format_version 4 (older stores, or FLUCTLIGHT_WRITE_FORMAT=4)
  wal/brain.wal.<NNN>          write-ahead log since the checkpoint (manifest `wal_seq`)
  recall_index.sqlite          recall sidecar (FTS5 text rows only); derived, rebuilt on open
```

Stores written before format 5 could also have `PATH.flct.wal.NNN` and
`PATH.flct.index.sqlite` *beside* the directory (the directory only appeared at the first
checkpoint). Opening such a store with this build adopts them: sibling WAL segments of a
store with no checkpoint are moved into `wal/` and replayed, sibling WAL of a checkpointed
store is covered by the checkpoint and deleted, and the sidecar is moved in.

The generation, its WAL and the sidecar move together; see
[runbooks/hermes-style-agent-upgrade.md](runbooks/hermes-style-agent-upgrade.md).

## manifest.json

| field | meaning |
|---|---|
| `format_version` | `4` (segments) or `5` (pack). A build refuses versions it does not know. |
| `wal_seq`, `wal_checkpoint_seq` | WAL position the checkpoint covers |
| `segments` | v4: the `<name>.seg` files. v5: the logical segments inside the pack |
| `pack` | v5 only: `{"file": "brain.flp", "bytes": <size>}`. A pack of any other size fails to open. |
| `embedding_metric`, `recall_mode` | optional, written once set: how recalls with a cue vector are ranked, `cosine` or `dot` and `calm` or `legacy` (`set_embedding_metric` / `set_recall_mode`, or the SDK `connect_*` arguments). Absent or unknown values (an unknown one is logged) fall back to `FLUCTLIGHT_EMBEDDING_METRIC` / `FLUCTLIGHT_RECALL_MODE`, then `cosine` / `calm`. Builds that predate them ignore them and drop them at their next checkpoint. |
| tenant / fence / durability fields | unchanged from v4 |

## Format 5: `brain.flp` (FLCT5)

```text
offset 0   header   (32 B)  "FLCT5PK\0" | version u32 = 5 | flags u32 | reserved u64 |
                            reserved u32 | crc32(header[0..28]) u32
           sections         payloads back to back; raw "slab" sections start 64-byte aligned
           directory        count varint, then per section: name, codec u8 (0 raw, 1 deflate),
                            offset, stored_len, raw_len (varints), crc32(stored bytes) u32
end - 24   footer   (24 B)  directory offset u64 | directory length u32 |
                            crc32(directory) u32 | "FLCT5END"
```

All integers are little-endian. Every byte that is read is covered by a CRC32 (IEEE): the
header, the directory, and each section before it is inflated. The inflated length must equal
`raw_len`. A flipped bit, a truncated file, a size that disagrees with the manifest or a section
that inflates to the wrong length is a load error naming the section, never a silently
different brain. The file is written to a temporary name, fsynced and renamed, then the
manifest is written.

Deflated sections are raw DEFLATE streams written at level 4. The level is not recorded and the
reader accepts any valid stream, so packs written at another level open unchanged. The
checkpoint verifies every engram (re-grows its ensembles, decodes its vector code, compares its
semantic links) and deflates the sections on a few threads; the bytes do not depend on the
thread count.

### Sections

| sections | contents |
|---|---|
| `life`, `development`, `neuromodulators`, `prefrontal`, `attention_schema`, `predictive_loop`, `worldview`, `global_workspace`, `connectome`, `core_memories`, `autonomic`, `muon`, `tau`, `swarm` | the v4 segment of the same name, bincode, deflated |
| `hip.meta` | engram count, genome version, neuron codec, vector seed, life table, digest of the re-grown ensembles |
| `hip.id`, `hip.life`, `hip.tick`, `hip.small`, `hip.sep_index`, `hip.salience`, `hip.hint`, `hip.rag` | engram columns: UUIDs raw, life ids as indexes into the life table, ticks as zigzag deltas, small counters as varints, floats byte-shuffled |
| `hip.content`, `hip.context`, `hip.optional` | episode text (length-prefixed), optional fields behind a presence mask |
| `hip.genome`, `hip.explicit` | how each engram's EC / DG / CA3 ensembles are recovered (below) |
| `hip.vkind`, `hip.vexact`, `vq.head`, `vq.plane<j>` | semantic vectors (below) |
| `sem.links`, `sem.exceptions`, `sem.centroids` | semantic field: per engram whether its vector is the episode vector and whether its EC projection re-derives; anything else is stored explicitly |
| `graph.ends`, `graph.region`, `graph.coact`, `graph.values`, `graph.neuron_regions` | synapses as zigzag-delta neuron ordinals, region bytes, co-activation counts, weights through a value dictionary; one region byte per table neuron |
| `cortex.tokens`, `cortex.eligibility`, `cortex` | cortex token strengths and eligibility as ordinals, the rest as bincode |
| `amygdala`, `recent_separations`, `neurons.extra` | tags as engram ordinals + dictionary floats; the separation window as engram ordinals; neurons that appear in no engram |
| `hip.speaker` | optional: the speaker parsed from each engram's leading `Name:` when it was written (CALM speaker lane): a dictionary of names, then one varint per engram (0 = none, `k` = name `k - 1`). A pack without it re-parses the speakers from the text. Readers that predate it skip it (sections are looked up by name) and do not write it back. |

**Neuron table.** Neuron ids are 64-bit hashes. The pack numbers them in first-seen order over
the engrams' (EC, DG, CA3) ensembles, then `neurons.extra`; every other section refers to
neurons by that ordinal.

**Genomes.** An engram's ensembles are pure functions of its text, ids, tick, vector and the
dentate separator count (0..=6). The writer re-derives them and, when they match bit for bit,
stores only the separator count (`Separated`), or nothing for fast-ingest engrams. An engram
whose ensembles do not re-derive (edited, re-keyed mid-migration, written by an older codec
path) is stored explicitly in `hip.explicit`. The reader re-derives, compares the result with
the digest in `hip.meta`, and fails the load on a mismatch.

**Vectors.** `hip.vkind` holds one byte per engram: 0 no vector, 1 coded, 2 exact f32 in
`hip.vexact`. A coded vector of dimension `d >= 64` is the code made when the brain ingested it:

1. `seed` is a splitmix64 hash of the store's `life_id` (recorded in `hip.meta`). The
   rotation is two rounds of (random sign flip, normalised Walsh-Hadamard transform on blocks
   of the largest power of two dividing the padded width, random permutation) over `d` padded
   to a multiple of 64 (768 stays 768, in blocks of 256), all drawn from `seed`.
2. The unit vector is rotated; each coordinate is quantized to `b` bits (default 8) with a
   symmetric step fitted per vector to maximise the cosine to the rotated vector.
3. Stored: the exact norm and fit cosine in `vq.head`, and the `b` bit planes plane-major
   across the store, `vq.plane0` (the sign of every rotated coordinate) to `vq.plane<b-1>`,
   each a raw 64-byte-aligned slab.

The brain experiences the decoded vector, so the vector it recalls with right after a write,
after WAL replay and after reopening the pack are the same bits. WAL records keep the original
vector; replay encodes it again with the same seed and gets the same code. Vectors that never
went through the code (shorter than 64, written with `FLUCTLIGHT_VECTOR_CODE=off`, loaded from
a v4 store, or changed by reconsolidation) stay exact.

Derived state is not stored: the synapse pair index, adjacency, the sign sketches and the
ensembles are rebuilt on open. The CALM index (BM25 postings and same-stream neighbour links,
`crates/fluctlightdb/src/calm.rs`) is built from the engrams on first use.

### Settings

| variable | default | effect |
|---|---|---|
| `FLUCTLIGHT_WRITE_FORMAT` | `5` | `4` writes v4 segments (rollback, below) |
| `FLUCTLIGHT_VECTOR_BITS` | `8` | bits per rotated coordinate for new vectors (1..=8) |
| `FLUCTLIGHT_VECTOR_CODE` | on | `off` keeps new vectors exact f32 |
| `FLUCTLIGHT_PACK_THREADS` | available cores, at most 4 | threads a checkpoint uses for the engram checks and deflate; `1` keeps it on the calling thread. Checkpoints of fewer than 128 engrams use one thread |
| `FLUCTLIGHT_SIGN_SHORTLIST_MIN` | `16384` | slabs this large rank by sign-sketch Hamming distance first and rescore the `max(8k, 1024)` nearest exactly; `0` disables |

## Recall sidecar: `recall_index.sqlite`

SQLite (WAL journal) holding the lexical lane of recall. It is derived from the brain and
holds no vectors:

| table | contents |
|---|---|
| `engram_fts` | FTS5 (`unicode61`): `content`, `engram_id UNINDEXED`, one row per engram |
| `engram_fts_rows` | `(fts_rowid, engram_id)` mirror of `engram_fts`, indexed by `engram_id`, so a re-write deletes by rowid |
| `meta` | `layout = 2` after a rebuild |

The semantic lane reads the brain's in-memory vector slab (decoded from the pack, or the
v4 vectors): an exact cosine scan, or the sign-sketch shortlist above
`FLUCTLIGHT_SIGN_SHORTLIST_MIN` rows. Nothing in the sidecar is consulted for it.

On open the sidecar must index exactly the brain's engrams, one row each. A missing file,
a sidecar from another state of the store (an older copy, extra or missing engrams) or a
duplicated row is rebuilt from the brain in one transaction; WAL replay then indexes the
replayed engrams as it applies them. Sidecars written before this layout also carried
`engram_vec` (every vector again as f32 blobs, for an HNSW graph rebuilt on each open):
that table is dropped and the file vacuumed on the first open. Older builds opening a
layout-2 sidecar recreate an empty `engram_vec` and only use it above 50,000 vectors.

## Format 4: segments

`generations/gen-<N>/<name>.seg`, one bincode segment per lane with a CRC32 header, named in
`segments`. Step 1 stores (`semantic_vectors_in_hippocampus`, `graph_omits_pair_index`) keep
each vector once in `hippocampus.seg`; older stores are read through their original shapes
(`legacy_*` readers, `tests/legacy_v4_fixture.rs`).

## Upgrades and rollback

- A v4 store opens as before. Its next checkpoint (`checkpoint()`, sleep, close) writes a v5
  generation; the v4 generation stays on disk until generation retention removes it.
- Builds before format 5 cannot read a v5 generation; they stop with
  `unsupported brain format version 5`. To roll back, open the store with this build and
  `FLUCTLIGHT_WRITE_FORMAT=4` and checkpoint: the new generation is v4 (vectors stay at their
  decoded values).
- `fluctlight-segprobe` and `fluctlight-dumpgraph` read either layout.
- Builds from before `hip.speaker` and the recall settings open a pack that has them. Their
  next checkpoint drops both: this build then re-parses the speakers from the text, and the
  store's metric and recall mode fall back to the environment and defaults until set again.

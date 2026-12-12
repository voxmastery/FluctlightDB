# legacy_v4_main_08c15b7f

A small v4 brain directory written by the **original** segment code (commit `08c15b7f`,
`main` before the step-1 storage changes), used by `tests/legacy_v4_fixture.rs`.

It has everything the old layout carried:

- `graph.seg` with the serialized `(from, to)` synapse pair index;
- `semantic.seg` with every engram vector (also present in `hippocampus.seg` episodes);
- `life.seg` on codec FLCT1;
- a WAL tail (`wal/brain.wal.001`, seq 23-25) of three uncheckpointed `experience` records
  whose 16-d `semantic_vector`s are JSON float arrays.

`expected_main.json` holds what the original build reported after opening this directory
(twice, from fresh copies, identical): engram / synapse / vector / centroid counts and the
ranked top-5 engram ids for five cues, with and without the cue vector, plus the
deterministic vectors used to write it.

Regenerate (only ever with the original code): copy `make_fixture.rs.txt` to
`crates/fluctlightdb/tests/zz_mkfixture.rs` in a checkout of `08c15b7f` and run
`FIXTURE_OUT=<dir> cargo test --release -p fluctlightdb --test zz_mkfixture -- --ignored`,
then keep `<dir>/brain` (CURRENT generation only) and `<dir>/expected_main.json`.

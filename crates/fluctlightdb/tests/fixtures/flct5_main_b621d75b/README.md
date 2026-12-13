# flct5_main_b621d75b

A small v5 (FLCT5 pack) brain directory written by `main` at commit `b621d75b`, the last
build before CALM recall, used by `tests/flct5_main_fixture.rs`.

- 20 engrams in two sessions (contexts `session_1`, `session_2`): 18 turns written as
  `Speaker: text`, one turn without a speaker prefix and one episode without a vector;
- 16-d `semantic_vector`s of different lengths (hashed bag of words, scaled by a factor that
  depends on the text), so cosine and dot product rank differently;
- one `sleep()` between the sessions; the pack (`brain.flp`) holds the first 17 engrams and a
  WAL tail (`wal/brain.wal.001`) holds three more uncheckpointed `experience` records;
- no `hip.speaker` section (the pack predates it) and no recall sidecar (rebuilt on open).

`expected_main.json` holds what that build reported after opening this directory (twice, from
fresh copies, identical): engram ids in order, engram / synapse / vector / centroid counts,
and the ranked top-5 engram ids for five cues with and without the cue vector, plus the cue
vectors. With `recall_mode = legacy` the current build must return exactly these lists.

Regenerate (only ever with that build): copy `make_fixture.rs.txt` to
`crates/fluctlightdb/tests/zz_mkfixture_flct5.rs` in a checkout of `b621d75b` and run
`FIXTURE_OUT=<dir> cargo test --release -p fluctlightdb --test zz_mkfixture_flct5 -- --ignored`,
then keep `<dir>/brain` (`CURRENT`, the CURRENT generation and `wal/`) and
`<dir>/expected_main.json`.

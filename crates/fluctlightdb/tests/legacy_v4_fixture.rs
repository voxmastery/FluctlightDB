//! A v4 brain written by the original segment code must keep loading, recalling and
//! replaying exactly as it did, and must upgrade to the v5 pack (FLCT5) on its next checkpoint
//! without losing anything. Fixture: `tests/fixtures/legacy_v4_main_08c15b7f` (see README).

use std::path::{Path, PathBuf};

use fluctlightdb::brain::FluctlightBrain;
use fluctlightdb::id::CODEC_FLCT1;
use fluctlightdb::semantic::project_to_ec_neurons;
use fluctlightdb::types::Episode;
use fluctlightdb::VectorRecallMode;

fn fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/legacy_v4_main_08c15b7f")
}

fn copy_dir(src: &Path, dst: &Path) {
    std::fs::create_dir_all(dst).unwrap();
    for e in std::fs::read_dir(src).unwrap().flatten() {
        let to = dst.join(e.file_name());
        if e.path().is_dir() {
            copy_dir(&e.path(), &to);
        } else {
            std::fs::copy(e.path(), to).unwrap();
        }
    }
}

fn expected() -> serde_json::Value {
    serde_json::from_str(&std::fs::read_to_string(fixture().join("expected_main.json")).unwrap())
        .unwrap()
}

fn cue_vector(exp: &serde_json::Value, cue: &str) -> Vec<f32> {
    exp["cue_vectors"][cue]
        .as_array()
        .unwrap()
        .iter()
        .map(|x| x.as_f64().unwrap() as f32)
        .collect()
}

fn recall(brain: &FluctlightBrain, exp: &serde_json::Value) -> serde_json::Value {
    let mut out = serde_json::Map::new();
    for cue in exp["recall"].as_object().unwrap().keys() {
        let v = cue_vector(exp, cue);
        let ids = |r: fluctlightdb::types::ActivationResult| -> Vec<String> {
            r.recalls.iter().map(|x| x.engram_id.to_string()).collect()
        };
        out.insert(
            cue.clone(),
            serde_json::json!({
                "with_vector": ids(brain.activate_scoped(cue, Some(&v), None, 5)),
                "without_vector": ids(brain.activate_scoped(cue, None, None, 5)),
            }),
        );
    }
    serde_json::Value::Object(out)
}

/// [`recall`] with vector-cue recall set to `mode` on this store.
fn recall_in(
    brain: &mut FluctlightBrain,
    exp: &serde_json::Value,
    mode: VectorRecallMode,
) -> serde_json::Value {
    brain.set_vector_recall_mode(mode);
    recall(brain, exp)
}

/// CALM lists are well formed: `k` distinct ids of engrams in the brain, the same on a second
/// call; the no-vector lists do not depend on the vector-cue mode.
fn check_calm(
    brain: &FluctlightBrain,
    exp: &serde_json::Value,
    calm: &serde_json::Value,
    legacy: &serde_json::Value,
) {
    let ids: std::collections::HashSet<String> = brain
        .hippocampus
        .engrams
        .iter()
        .map(|e| e.id.to_string())
        .collect();
    let k = ids.len().min(5);
    assert_eq!(
        &recall(brain, exp),
        calm,
        "CALM recall is not deterministic"
    );
    for cue in exp["recall"].as_object().unwrap().keys() {
        let list: Vec<&str> = calm[cue]["with_vector"]
            .as_array()
            .unwrap()
            .iter()
            .map(|x| x.as_str().unwrap())
            .collect();
        assert_eq!(list.len(), k, "{cue}");
        let distinct: std::collections::HashSet<&str> = list.iter().copied().collect();
        assert_eq!(distinct.len(), k, "{cue}");
        assert!(list.iter().all(|id| ids.contains(*id)), "{cue}");
        assert_eq!(
            calm[cue]["without_vector"], legacy[cue]["without_vector"],
            "{cue}"
        );
    }
}

fn current_generation(store: &Path) -> PathBuf {
    fluctlightdb::manifest::active_generation_dir(store).unwrap()
}

fn manifest(store: &Path) -> serde_json::Value {
    serde_json::from_str(
        &std::fs::read_to_string(current_generation(store).join("manifest.json")).unwrap(),
    )
    .unwrap()
}

#[test]
fn legacy_v4_store_loads_recalls_and_upgrades() {
    let exp = expected();
    let tmp = tempfile::tempdir().unwrap();
    let store = tmp.path().join("brain");
    copy_dir(&fixture().join("brain"), &store);
    let old_manifest = manifest(&store);
    assert!(old_manifest.get("graph_omits_pair_index").is_none());
    let old_generation_bytes: u64 = std::fs::read_dir(current_generation(&store))
        .unwrap()
        .map(|e| e.unwrap().metadata().unwrap().len())
        .sum();

    let mut brain = FluctlightBrain::open(&store).unwrap();

    // Same state the original build reported (the WAL tail of JSON-array records replayed).
    assert_eq!(brain.hippocampus.engrams.len() as u64, exp["engrams"]);
    assert_eq!(brain.graph.synapse_count() as u64, exp["synapses"]);
    assert_eq!(
        brain.semantic.engram_vectors.len() as u64,
        exp["semantic_vectors"]
    );
    assert_eq!(brain.semantic.centroids.len() as u64, exp["centroids"]);
    // An FLCT1 brain stays on FLCT1 and is not queued for re-keying.
    assert_eq!(brain.life.neuron_codec, CODEC_FLCT1);
    assert_eq!(brain.status().rekey_pending, 0);

    // Both vector copies agree, and every stored EC projection (computed by the original
    // build) is reproduced by this build's FLCT1 projection: a cross-build pin of FLCT1.
    let mut checked = 0;
    for e in &brain.hippocampus.engrams {
        let Some(v) = e.episode.semantic_vector.as_deref() else {
            continue;
        };
        assert_eq!(brain.semantic.engram_vectors.get(&e.id), Some(v));
        assert_eq!(
            brain.semantic.ec_semantic_neurons.get(&e.id).unwrap(),
            &project_to_ec_neurons(v, e.life_id, e.id, CODEC_FLCT1),
            "FLCT1 projection differs from the one the original build stored"
        );
        checked += 1;
    }
    assert_eq!(checked, 23);

    // Recall is what the original build returned, with and without cue vectors.
    // With a cue vector, in `legacy` recall mode, it is exactly what the original build
    // returned (CALM, the default, ranks differently by design and is checked below). Without
    // one the original build answered from an empty sidecar (the fixture ships without one and
    // that build did not rebuild it), so only the three WAL-replayed engrams were lexical
    // candidates; see README. The sidecar is now rebuilt on open, and the no-vector lists
    // are pinned to the full index instead. Each single-engram list the original build
    // returned (a WAL engram) is still recalled.
    let got = recall_in(&mut brain, &exp, VectorRecallMode::Legacy);
    let full: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(fixture().join("expected_full_sidecar.json")).unwrap(),
    )
    .unwrap();
    for (cue, want) in exp["recall"].as_object().unwrap() {
        assert_eq!(got[cue]["with_vector"], want["with_vector"], "{cue}");
        assert_eq!(
            got[cue]["without_vector"], full["without_vector"][cue],
            "{cue}"
        );
        let old = want["without_vector"].as_array().unwrap();
        if old.len() == 1 {
            assert!(
                got[cue]["without_vector"]
                    .as_array()
                    .unwrap()
                    .contains(&old[0]),
                "{cue}"
            );
        }
    }

    let calm = recall_in(&mut brain, &exp, VectorRecallMode::Calm);
    check_calm(&brain, &exp, &calm, &got);

    // Mutate (the pair index must be rebuilt, or this would duplicate edges), then write a
    // checkpoint in the new layout and reopen.
    let mut ep = Episode::new("Caroline adopted two cats from the shelter", "fixture", 0.6);
    ep.semantic_vector = Some(cue_vector(&exp, "what did Caroline research"));
    brain.experience(ep).unwrap();
    let synapses = brain.graph.synapses.clone();
    let vectors: Vec<(uuid::Uuid, Vec<f32>)> = brain
        .semantic
        .engram_vectors
        .iter()
        .map(|(id, v)| (*id, v.to_vec()))
        .collect();
    let ec = brain.semantic.ec_semantic_neurons.clone();
    let before_legacy = recall_in(&mut brain, &exp, VectorRecallMode::Legacy);
    let before = recall_in(&mut brain, &exp, VectorRecallMode::Calm);
    let mut pairs: Vec<(u64, u64)> = synapses.iter().map(|s| (s.from.0, s.to.0)).collect();
    pairs.sort_unstable();
    let n = pairs.len();
    pairs.dedup();
    assert_eq!(
        pairs.len(),
        n,
        "duplicate (from, to) synapse after legacy load"
    );
    brain.checkpoint().unwrap();
    drop(brain);

    // The upgrade checkpoint is a single v5 pack.
    let m = manifest(&store);
    assert_eq!(m["format_version"], 5);
    assert_eq!(m["pack"]["file"], "brain.flp");
    let mut files: Vec<String> = std::fs::read_dir(current_generation(&store))
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    files.sort();
    assert_eq!(files, ["brain.flp", "manifest.json"]);
    let pack_bytes = std::fs::metadata(current_generation(&store).join("brain.flp"))
        .unwrap()
        .len();
    assert!(
        pack_bytes < old_generation_bytes,
        "v5 pack {pack_bytes} >= v4 generation {old_generation_bytes}"
    );

    let mut brain = FluctlightBrain::open(&store).unwrap();
    assert_eq!(brain.vector_recall_mode(), VectorRecallMode::Calm);
    assert_eq!(brain.life.neuron_codec, CODEC_FLCT1);
    assert_eq!(brain.graph.synapses.len(), synapses.len());
    for (a, b) in brain.graph.synapses.iter().zip(&synapses) {
        assert_eq!(
            (a.from, a.to, a.weight.to_bits()),
            (b.from, b.to, b.weight.to_bits())
        );
    }
    assert_eq!(brain.semantic.engram_vectors.len(), vectors.len());
    for (id, v) in &vectors {
        assert_eq!(brain.semantic.engram_vectors.get(id), Some(v.as_slice()));
    }
    assert_eq!(brain.semantic.ec_semantic_neurons, ec);
    assert_eq!(recall(&brain, &exp), before);
    assert_eq!(
        recall_in(&mut brain, &exp, VectorRecallMode::Legacy),
        before_legacy
    );
}

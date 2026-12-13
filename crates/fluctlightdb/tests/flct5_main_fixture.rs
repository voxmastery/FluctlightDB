//! An FLCT5 store written by the build before CALM recall (`main` at `b621d75b`) opens,
//! replays its WAL tail and recalls. In `legacy` recall mode it ranks exactly as that build
//! did; CALM (the default) ranks it although the pack has no speaker section; a checkpoint by
//! this build adds the section and the recall settings without changing any ranking.
//! Fixture: `tests/fixtures/flct5_main_b621d75b` (see README).

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use fluctlightdb::brain::FluctlightBrain;
use fluctlightdb::{EmbeddingMetric, RecallSettings, VectorRecallMode};

fn fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/flct5_main_b621d75b")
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

fn manifest(store: &Path) -> serde_json::Value {
    let generation = fluctlightdb::manifest::active_generation_dir(store).unwrap();
    serde_json::from_str(&std::fs::read_to_string(generation.join("manifest.json")).unwrap())
        .unwrap()
}

fn content_of(brain: &FluctlightBrain, id: &str) -> String {
    brain
        .hippocampus
        .engrams
        .iter()
        .find(|e| e.id.to_string() == id)
        .unwrap()
        .episode
        .content
        .clone()
}

/// CALM lists: 5 distinct ids of engrams in the brain, deterministic; the no-vector lists are
/// those of the original build.
fn check_calm(brain: &FluctlightBrain, exp: &serde_json::Value, calm: &serde_json::Value) {
    let ids: HashSet<String> = brain
        .hippocampus
        .engrams
        .iter()
        .map(|e| e.id.to_string())
        .collect();
    assert_eq!(
        &recall(brain, exp),
        calm,
        "CALM recall is not deterministic"
    );
    for (cue, want) in exp["recall"].as_object().unwrap() {
        let list: Vec<&str> = calm[cue]["with_vector"]
            .as_array()
            .unwrap()
            .iter()
            .map(|x| x.as_str().unwrap())
            .collect();
        let distinct: HashSet<&str> = list.iter().copied().collect();
        assert_eq!((list.len(), distinct.len()), (5, 5), "{cue}");
        assert!(list.iter().all(|id| ids.contains(*id)), "{cue}");
        assert_eq!(calm[cue]["without_vector"], want["without_vector"], "{cue}");
    }
}

#[test]
fn flct5_store_from_main_opens_recalls_and_upgrades() {
    let exp = expected();
    let tmp = tempfile::tempdir().unwrap();
    let store = tmp.path().join("brain");
    copy_dir(&fixture().join("brain"), &store);
    let old = manifest(&store);
    assert_eq!(old["format_version"], 5);
    assert!(old.get("recall_mode").is_none() && old.get("embedding_metric").is_none());

    let mut brain = FluctlightBrain::open(&store).unwrap();

    // The state the original build reported, WAL tail replayed.
    assert_eq!(brain.hippocampus.engrams.len() as u64, exp["engrams"]);
    let order: Vec<String> = brain
        .hippocampus
        .engrams
        .iter()
        .map(|e| e.id.to_string())
        .collect();
    assert_eq!(serde_json::json!(order), exp["engram_ids"]);
    assert_eq!(brain.graph.synapse_count() as u64, exp["synapses"]);
    assert_eq!(
        brain.semantic.engram_vectors.len() as u64,
        exp["semantic_vectors"]
    );
    assert_eq!(brain.semantic.centroids.len() as u64, exp["centroids"]);
    // No settings in the old manifest: process defaults (CALM, cosine).
    assert_eq!(brain.recall_settings(), RecallSettings::default());
    assert_eq!(brain.vector_recall_mode(), VectorRecallMode::Calm);
    assert_eq!(brain.embedding_metric(), EmbeddingMetric::Cosine);

    // Legacy mode: exactly the original build's rankings, with and without cue vectors.
    brain.set_vector_recall_mode(VectorRecallMode::Legacy);
    let legacy = recall(&brain, &exp);
    assert_eq!(legacy, exp["recall"]);

    // CALM: well formed. Its lexical and speaker lanes work on this pack (speakers parsed
    // from the text): the turn that names the workshop, said by the speaker the cue names,
    // comes first.
    brain.set_vector_recall_mode(VectorRecallMode::Calm);
    let calm = recall(&brain, &exp);
    check_calm(&brain, &exp, &calm);
    let top = calm["When is Melanie's pottery workshop?"]["with_vector"][0]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(
        content_of(&brain, &top),
        "Melanie: The pottery workshop is next Friday."
    );

    // Dot product: also well formed; back to cosine.
    brain.set_embedding_metric(EmbeddingMetric::Dot);
    let dot = recall(&brain, &exp);
    check_calm(&brain, &exp, &dot);
    brain.set_embedding_metric(EmbeddingMetric::Cosine);
    assert_eq!(recall(&brain, &exp), calm);

    // Upgrade checkpoint by this build: settings in the manifest, rankings unchanged.
    brain.checkpoint().unwrap();
    drop(brain);
    let m = manifest(&store);
    assert_eq!(m["format_version"], 5);
    assert_eq!(m["recall_mode"], "calm");
    assert_eq!(m["embedding_metric"], "cosine");

    let mut brain = FluctlightBrain::open(&store).unwrap();
    assert_eq!(
        brain.recall_settings(),
        RecallSettings {
            embedding_metric: Some(EmbeddingMetric::Cosine),
            recall_mode: Some(VectorRecallMode::Calm),
        }
    );
    assert_eq!(recall(&brain, &exp), calm);
    brain.set_vector_recall_mode(VectorRecallMode::Legacy);
    assert_eq!(recall(&brain, &exp), legacy);
}

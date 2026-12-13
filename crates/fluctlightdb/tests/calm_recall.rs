//! CALM recall through the public API: the speaker lane, the recall settings and how they
//! are persisted with a store (manifest), and their process defaults (environment).

use std::path::Path;

use fluctlightdb::brain::FluctlightBrain;
use fluctlightdb::test_env::EnvGuard;
use fluctlightdb::types::Episode;
use fluctlightdb::{EmbeddingMetric, RecallSettings, VectorRecallMode};

const ENV: [&str; 2] = ["FLUCTLIGHT_EMBEDDING_METRIC", "FLUCTLIGHT_RECALL_MODE"];

fn manifest(store: &Path) -> serde_json::Value {
    let generation = fluctlightdb::manifest::active_generation_dir(store).unwrap();
    serde_json::from_str(&std::fs::read_to_string(generation.join("manifest.json")).unwrap())
        .unwrap()
}

fn write(brain: &mut FluctlightBrain, text: &str, vector: Vec<f32>) -> uuid::Uuid {
    let mut ep = Episode::new(text, "chat", 0.6);
    ep.semantic_vector = Some(vector);
    let r = brain.experience(ep).unwrap();
    assert!(!r.gate_rejected, "{text}");
    r.engram_id
}

#[test]
fn a_named_speaker_lifts_their_turns() {
    let env = EnvGuard::acquire(&ENV);
    env.remove(ENV[0]);
    env.remove(ENV[1]);
    let mut brain = FluctlightBrain::new();
    // Same vector for both, the cue vector far from it: only the text lanes separate them.
    let caroline = write(
        &mut brain,
        "Caroline: the garden finally produced ripe tomatoes",
        vec![0.2, 0.9, 0.1],
    );
    let melanie = write(
        &mut brain,
        "Melanie: our garden finally produced ripe tomatoes",
        vec![0.2, 0.9, 0.1],
    );
    for (cue, first) in [
        ("what did MELANIE grow?", melanie),
        ("what did caroline grow?", caroline),
    ] {
        let r = brain.activate_scoped(cue, Some(&[0.9, -0.1, 0.0]), None, 2);
        assert_eq!(r.recalls[0].engram_id, first, "{cue}");
        assert_eq!(r.hops, 0, "CALM recall does not spread through the graph");
    }
}

#[test]
fn settings_are_persisted_with_the_store() {
    let env = EnvGuard::acquire(&ENV);
    env.remove(ENV[0]);
    env.remove(ENV[1]);
    let dir = tempfile::tempdir().unwrap();
    let store = dir.path().join("brain");
    {
        let mut brain = FluctlightBrain::open(&store).unwrap();
        write(&mut brain, "Jon: a first note", vec![1.0, 0.0]);
        brain.checkpoint().unwrap();
        let m = manifest(&store);
        // Nothing set: nothing persisted (the defaults may change; the store keeps none).
        assert!(m.get("recall_mode").is_none() && m.get("embedding_metric").is_none());
        brain.set_embedding_metric(EmbeddingMetric::Dot);
        brain.set_vector_recall_mode(VectorRecallMode::Legacy);
        // No write since the checkpoint: closing the store still persists the settings.
    }
    let m = manifest(&store);
    assert_eq!(m["embedding_metric"], "dot");
    assert_eq!(m["recall_mode"], "legacy");
    {
        let mut brain = FluctlightBrain::open(&store).unwrap();
        assert_eq!(
            brain.recall_settings(),
            RecallSettings {
                embedding_metric: Some(EmbeddingMetric::Dot),
                recall_mode: Some(VectorRecallMode::Legacy),
            }
        );
        assert_eq!(brain.embedding_metric(), EmbeddingMetric::Dot);
        assert_eq!(brain.vector_recall_mode(), VectorRecallMode::Legacy);
        brain.set_vector_recall_mode(VectorRecallMode::Calm);
    }
    let brain = FluctlightBrain::open(&store).unwrap();
    assert_eq!(brain.vector_recall_mode(), VectorRecallMode::Calm);
    assert_eq!(brain.embedding_metric(), EmbeddingMetric::Dot);
}

#[test]
fn environment_sets_defaults_and_store_settings_win() {
    let env = EnvGuard::acquire(&ENV);
    env.set(ENV[0], "dot");
    env.set(ENV[1], "legacy");
    let dir = tempfile::tempdir().unwrap();
    let store = dir.path().join("brain");
    {
        let mut brain = FluctlightBrain::open(&store).unwrap();
        assert_eq!(brain.embedding_metric(), EmbeddingMetric::Dot);
        assert_eq!(brain.vector_recall_mode(), VectorRecallMode::Legacy);
        assert_eq!(brain.recall_settings(), RecallSettings::default());
        write(&mut brain, "Jon: a note", vec![1.0, 0.0]);
        brain.checkpoint().unwrap();
        // Defaults from the environment are not written into the store.
        assert!(manifest(&store).get("recall_mode").is_none());
        brain.set_vector_recall_mode(VectorRecallMode::Calm);
    }
    env.set(ENV[1], "legacy");
    let brain = FluctlightBrain::open(&store).unwrap();
    assert_eq!(
        brain.vector_recall_mode(),
        VectorRecallMode::Calm,
        "store wins"
    );
    assert_eq!(
        brain.embedding_metric(),
        EmbeddingMetric::Dot,
        "env default"
    );
    drop(brain);
    // Unknown values fall back to the defaults (with a warning) instead of failing.
    env.set(ENV[0], "manhattan");
    env.set(ENV[1], "fastest");
    let brain = FluctlightBrain::new();
    assert_eq!(brain.embedding_metric(), EmbeddingMetric::Cosine);
    assert_eq!(brain.vector_recall_mode(), VectorRecallMode::Calm);
}

#[test]
fn unknown_manifest_values_are_ignored() {
    let env = EnvGuard::acquire(&ENV);
    env.remove(ENV[0]);
    env.remove(ENV[1]);
    let dir = tempfile::tempdir().unwrap();
    let store = dir.path().join("brain");
    {
        let mut brain = FluctlightBrain::open(&store).unwrap();
        write(&mut brain, "Jon: a note", vec![1.0, 0.0]);
        brain.set_vector_recall_mode(VectorRecallMode::Legacy);
        brain.checkpoint().unwrap();
    }
    let path = fluctlightdb::manifest::active_generation_dir(&store)
        .unwrap()
        .join("manifest.json");
    let mut m = manifest(&store);
    m["recall_mode"] = "from-the-future".into();
    m["embedding_metric"] = "hamming".into();
    std::fs::write(&path, serde_json::to_vec_pretty(&m).unwrap()).unwrap();
    let brain = FluctlightBrain::open(&store).unwrap();
    assert_eq!(brain.recall_settings(), RecallSettings::default());
    assert_eq!(brain.vector_recall_mode(), VectorRecallMode::Calm);
    assert_eq!(brain.hippocampus.engrams.len(), 1);
}

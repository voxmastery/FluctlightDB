//! Deterministic write-path fingerprint (diagnostic, `#[ignore]`d).
//!
//! A normal fill is not reproducible run to run: `life_id` and every engram id are
//! random v4 UUIDs (DG neuron ids are seeded with `life_id`), and hot-path compaction is
//! rate-limited by wall-clock time. This test removes exactly those three sources: a
//! fixed `life_id`, engram ids derived from the write index, hot-path compaction off and
//! an explicit `compact_internal` every `FL_FP_COMPACT_EVERY` writes instead. Everything
//! else is the production `experience()` sequence on a store on disk (WAL + SQLite FTS
//! sidecar) with the env `connect_embedded()` sets. It writes SHA-256 fingerprints of the
//! stored engrams (ids, contents, neuron sets, scores), the synapse list, and the ordered
//! `activate_scoped(cue, limit = 8)` results for the first 100 distinct punctuated
//! questions, so two builds can be compared byte for byte.
//!
//! Run (same file can be dropped into another checkout to fingerprint that build):
//! (FL_FP_DATASET=lme with FL_FP_DATA=longmemeval_s_cleaned.json for LongMemEval-S turns.)
//!   FL_FP_DATA=/path/locomo10.json FL_FP_N=5882 FL_FP_OUT=/tmp/fp.json \
//!   cargo test -p fluctlightdb --release --lib write_fingerprint -- --ignored --nocapture

use sha2::{Digest, Sha256};
use uuid::Uuid;

use super::*;

fn locomo_turns_and_cues(path: &str) -> (Vec<String>, Vec<String>) {
    let data: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(path).expect("read data")).unwrap();
    let items: Vec<serde_json::Value> = match data {
        serde_json::Value::Array(a) => a,
        serde_json::Value::Object(o) => o.into_iter().map(|(_, v)| v).collect(),
        _ => panic!("unexpected data"),
    };
    let mut turns = Vec::new();
    let mut cues = Vec::new();
    for item in &items {
        let conv = item.get("conversation").and_then(|c| c.as_object());
        if let Some(conv) = conv {
            let mut sess: Vec<(u64, &Vec<serde_json::Value>)> = conv
                .iter()
                .filter_map(|(k, v)| {
                    let n = k.strip_prefix("session_")?.parse::<u64>().ok()?;
                    Some((n, v.as_array()?))
                })
                .collect();
            sess.sort_by_key(|(n, _)| *n);
            for (_, turns_in) in sess {
                for t in turns_in {
                    let text = t.get("text").and_then(|x| x.as_str()).unwrap_or("").trim();
                    if !text.is_empty() {
                        let speaker = t
                            .get("speaker")
                            .and_then(|x| x.as_str())
                            .filter(|s| !s.is_empty())
                            .unwrap_or("user");
                        turns.push(format!("{speaker}: {text}"));
                    }
                }
            }
        }
        for qa in item
            .get("qa")
            .and_then(|q| q.as_array())
            .into_iter()
            .flatten()
        {
            let q = qa
                .get("question")
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .trim();
            if !q.is_empty() {
                cues.push(q.to_string());
            }
        }
    }
    (turns, cues)
}

/// LongMemEval-S: "role: content" over every haystack session once, file order (the
/// construction in benchmarks/recall_latency_bench.py).
fn lme_turns_and_cues(path: &str) -> (Vec<String>, Vec<String>) {
    let data: Vec<serde_json::Value> =
        serde_json::from_str(&std::fs::read_to_string(path).expect("read data")).unwrap();
    let mut turns = Vec::new();
    let mut cues = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for q in &data {
        cues.push(
            q.get("question")
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .trim()
                .to_string(),
        );
        let ids = q.get("haystack_session_ids").and_then(|x| x.as_array());
        let sessions = q.get("haystack_sessions").and_then(|x| x.as_array());
        if let (Some(ids), Some(sessions)) = (ids, sessions) {
            for (sid, sess) in ids.iter().zip(sessions) {
                if !seen.insert(sid.as_str().unwrap_or("").to_string()) {
                    continue;
                }
                for t in sess.as_array().into_iter().flatten() {
                    let text = t
                        .get("content")
                        .and_then(|x| x.as_str())
                        .unwrap_or("")
                        .trim();
                    if !text.is_empty() {
                        let role = t
                            .get("role")
                            .and_then(|x| x.as_str())
                            .filter(|s| !s.is_empty())
                            .unwrap_or("user");
                        turns.push(format!("{role}: {text}"));
                    }
                }
            }
        }
    }
    (turns, cues)
}

fn hex(h: Sha256) -> String {
    h.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

#[test]
#[ignore = "diagnostic: needs FL_FP_DATA (LoCoMo json); run with --ignored"]
fn write_fingerprint() {
    let data = std::env::var("FL_FP_DATA").expect("FL_FP_DATA");
    let n: usize = std::env::var("FL_FP_N")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(2000);
    let every: usize = std::env::var("FL_FP_COMPACT_EVERY")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(1000);
    let out = std::env::var("FL_FP_OUT").expect("FL_FP_OUT");
    // What FluctlightBrain.connect_embedded() sets, plus hot-path compaction off.
    for (k, v) in [
        ("FLUCTLIGHT_AGENT_ERGONOMICS", "1"),
        ("FLUCTLIGHT_CHORUS", "1"),
        ("FLUCTLIGHT_CHORUS_FAST", "1"),
        ("FLUCTLIGHT_CHORUS_FLOAT_RERANK", "1"),
        ("FLUCTLIGHT_FAST_INGEST", "1"),
        ("FLUCTLIGHT_AGENT_FAST", "1"),
        ("FLUCTLIGHT_CANDIDATE_CAP", "512"),
        ("FLUCTLIGHT_HOTPATH_COMPACT", "0"),
    ] {
        std::env::set_var(k, v);
    }
    std::env::remove_var("FLUCTLIGHT_VECTOR_FAST");

    let (turns, all_cues) = if std::env::var("FL_FP_DATASET").as_deref() == Ok("lme") {
        lme_turns_and_cues(&data)
    } else {
        locomo_turns_and_cues(&data)
    };
    let mut cues: Vec<String> = Vec::new();
    for c in all_cues {
        if c.chars().any(|ch| "?',\"*:()-".contains(ch)) && !cues.contains(&c) {
            cues.push(c);
        }
        if cues.len() == 100 {
            break;
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("fp");
    let mut brain = FluctlightBrain::open(&path).unwrap();
    brain.life.life_id = Uuid::from_u128(0x0f1c_7119_0000_4000_8000_0000_0000_0001);
    let mut policy = brain.retention_policy().clone();
    policy.retain_days = Some(30);
    policy.unless_verified = true;
    brain.set_retention_policy(policy);
    brain.agent.auto_consolidate = true;

    let mut rejected = 0usize;
    let mut compactions = Vec::new();
    // Wall time of each explicit compaction; reported separately, not part of any hash.
    let mut compact_ms: Vec<f64> = Vec::new();
    let t0 = std::time::Instant::now();
    for k in 0..n {
        let episode = Episode::new(turns[k % turns.len()].clone(), "api", 0.5);
        let id = Uuid::from_u128(0x0e00_0000_0000_4000_8000_0000_0000_0000 | k as u128);
        // == FluctlightBrain::experience(), with the assigned id fixed.
        if wal::wal_enabled() {
            brain
                .wal_append(&WalEntry::Experience {
                    episode: episode.clone(),
                    assigned_engram_id: Some(id),
                })
                .unwrap();
        }
        let report = brain
            .experience_internal_assigned(episode, true, Some(id))
            .unwrap();
        brain.agent_on_experience(report.engram_id);
        if !report.gate_rejected && !report.deduplicated {
            brain.cortex.eligibility.tag(report.engram_id);
        }
        rejected += report.gate_rejected as usize;
        if every > 0 && (k + 1) % every == 0 {
            let tc = std::time::Instant::now();
            let r = brain.compact_internal(false).unwrap();
            compact_ms.push(tc.elapsed().as_secs_f64() * 1000.0);
            compactions.push(serde_json::json!({
                "after_write": k + 1,
                "merged": r.merged_engrams,
                "deduped": r.deduped_synapses,
                "pruned": r.pruned_synapses,
            }));
        }
    }
    let fill_s = t0.elapsed().as_secs_f64();

    let mut he = Sha256::new();
    for e in &brain.hippocampus.engrams {
        he.update(
            serde_json::to_string(&(
                e.id,
                &e.episode.content,
                &e.neurons,
                &e.ec_neurons,
                &e.dg_neurons,
                e.salience.to_bits(),
                e.separation_index.to_bits(),
                e.encoded_at_tick,
                e.replay_count,
            ))
            .unwrap(),
        );
        he.update(b"\n");
    }
    let mut hg = Sha256::new();
    for s in &brain.graph.synapses {
        hg.update(s.from.0.to_le_bytes());
        hg.update(s.to.0.to_le_bytes());
        hg.update(s.weight.to_bits().to_le_bytes());
        hg.update([s.region as u8]);
    }
    let mut hr = Sha256::new();
    let mut first: Vec<serde_json::Value> = Vec::new();
    for cue in &cues {
        let res = brain.activate_scoped(cue, None, None, 8);
        let top: Vec<(String, u32)> = res
            .recalls
            .iter()
            .take(8)
            .map(|r| (r.engram_id.to_string(), r.activation.to_bits()))
            .collect();
        hr.update(serde_json::to_string(&top).unwrap());
        hr.update(b"\n");
        if first.len() < 3 {
            first.push(serde_json::json!({"cue": cue, "top": top}));
        }
    }
    let fp = serde_json::json!({
        "writes": n,
        "compact_every": every,
        "gate_rejected": rejected,
        "engrams": brain.hippocampus.engrams.len(),
        "synapses": brain.graph.synapse_count(),
        "compactions": compactions,
        "engrams_sha256": hex(he),
        "synapses_sha256": hex(hg),
        "recall_cues": cues.len(),
        "recall_sha256": hex(hr),
        "recall_sample": first,
        "fill_s": fill_s,
        "compact_ms": compact_ms,
    });
    std::fs::write(&out, serde_json::to_string_pretty(&fp).unwrap()).unwrap();
    println!("{}", serde_json::to_string(&fp).unwrap());
}

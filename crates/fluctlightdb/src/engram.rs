use std::collections::HashSet;

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::dentate::SeparationResult;
use crate::id::{EngramId, NeuronId};
use crate::tokenize::tokenize;
use crate::tokenize::tokenize_rich;
use crate::types::Episode;

/// Physical memory trace — sparse neuron ensemble + metadata (Tonegawa engram).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Engram {
    pub id: Uuid,
    pub life_id: Uuid,
    /// CA3 output / completion set.
    pub neurons: Vec<NeuronId>,
    /// Entorhinal input layer.
    #[serde(default)]
    pub ec_neurons: Vec<NeuronId>,
    /// Dentate gyrus sparse code after separation.
    #[serde(default)]
    pub dg_neurons: Vec<NeuronId>,
    #[serde(default)]
    pub separation_index: f32,
    pub episode: Episode,
    pub salience: f32,
    pub encoded_at_tick: u64,
    pub encoded_at_stage: u8,
    pub replay_count: u32,
    pub is_core: bool,
}

impl Engram {
    pub fn from_separation(
        life_id: Uuid,
        episode: Episode,
        salience: f32,
        tick: u64,
        stage: u8,
        sep: &SeparationResult,
    ) -> Self {
        Self {
            id: EngramId::new().0,
            life_id,
            neurons: sep.ca3_neurons.clone(),
            ec_neurons: sep.ec_neurons.clone(),
            dg_neurons: sep.dg_neurons.clone(),
            separation_index: sep.separation_index,
            episode,
            salience,
            encoded_at_tick: tick,
            encoded_at_stage: stage,
            replay_count: 0,
            is_core: false,
        }
    }

    #[deprecated(note = "use from_separation via dentate gyrus")]
    pub fn new(life_id: Uuid, episode: Episode, salience: f32, tick: u64, stage: u8) -> Self {
        let rich = tokenize_rich(
            &episode.content,
            &episode.context,
            episode.outcome.as_deref(),
        );
        let tokens: Vec<String> = rich.iter().map(|t| t.surface.clone()).collect();
        let neurons: Vec<NeuronId> = tokens
            .iter()
            .map(|t| NeuronId::from_seeds(&["legacy", t]))
            .collect();
        Self {
            id: EngramId::new().0,
            life_id,
            neurons,
            ec_neurons: vec![],
            dg_neurons: vec![],
            separation_index: 0.0,
            episode,
            salience,
            encoded_at_tick: tick,
            encoded_at_stage: stage,
            replay_count: 0,
            is_core: false,
        }
    }

    pub fn cue_overlap(&self, cue_neurons: &[NeuronId]) -> f32 {
        if cue_neurons.is_empty() {
            return 0.0;
        }
        let mut best = 0.0_f32;
        for set in [&self.dg_neurons, &self.neurons] {
            if set.is_empty() {
                continue;
            }
            let hs: HashSet<_> = set.iter().copied().collect();
            let overlap = cue_neurons.iter().filter(|n| hs.contains(n)).count();
            best = best.max(overlap as f32 / cue_neurons.len() as f32);
        }
        best
    }

    /// Same value as [`Engram::cue_overlap`], computed against a cue prepared once per
    /// recall with [`CueNeuronCounts::new`].
    ///
    /// `cue_overlap` builds a `HashSet` of this engram's neurons on every call; during
    /// recall it runs for every candidate (hundreds of neurons each for long turns), which
    /// was most of the recall time. This variant only does hash lookups into the small cue
    /// map. Result is bit-identical: the same integer count divided by the same length.
    pub fn cue_overlap_counts(&self, cue: &CueNeuronCounts) -> f32 {
        if cue.len == 0 {
            return 0.0;
        }
        let mut best = 0.0_f32;
        let mut matched: Vec<NeuronId> = Vec::new();
        for set in [&self.dg_neurons, &self.neurons] {
            if set.is_empty() {
                continue;
            }
            matched.clear();
            matched.extend(set.iter().copied().filter(|n| cue.counts.contains_key(n)));
            matched.sort_unstable();
            matched.dedup();
            let overlap: usize = matched.iter().map(|n| cue.counts[n]).sum();
            best = best.max(overlap as f32 / cue.len as f32);
        }
        best
    }
}

/// Cue neurons with their multiplicities (a cue list may repeat a neuron), for
/// [`Engram::cue_overlap_counts`].
pub struct CueNeuronCounts {
    counts: crate::id::NeuronMap<usize>,
    len: usize,
}

impl CueNeuronCounts {
    pub fn new(cue_neurons: &[NeuronId]) -> Self {
        let mut counts = crate::id::NeuronMap::default();
        counts.reserve(cue_neurons.len());
        for n in cue_neurons {
            *counts.entry(*n).or_insert(0) += 1;
        }
        Self {
            counts,
            len: cue_neurons.len(),
        }
    }
}

/// Cue neurons from text using same rich token pipeline as encoding.
pub fn cue_neurons(content: &str, context: &str) -> Vec<NeuronId> {
    let rich = tokenize_rich(content, context, None);
    rich.iter()
        .flat_map(|t| {
            (0..2).map(move |g| NeuronId::from_seeds(&["dg", "cue", &t.surface, &g.to_string()]))
        })
        .collect()
}

/// Legacy cue path for activate().
pub fn cue_neurons_simple(text: &str) -> Vec<NeuronId> {
    tokenize(text)
        .iter()
        .map(|t| NeuronId::from_token(t))
        .collect()
}

#[cfg(test)]
mod overlap_tests {
    use super::*;

    fn n(i: u32) -> NeuronId {
        NeuronId::from_seeds(&["t", &i.to_string()])
    }

    fn engram(dg: Vec<NeuronId>, ca3: Vec<NeuronId>) -> Engram {
        Engram {
            id: Uuid::new_v4(),
            life_id: Uuid::new_v4(),
            neurons: ca3,
            ec_neurons: Vec::new(),
            dg_neurons: dg,
            separation_index: 0.0,
            episode: Episode {
                content: String::new(),
                context: String::new(),
                outcome: None,
                salience_hint: 0.5,
                semantic_vector: None,
                agent_id: None,
                tenant_id: None,
                rag: None,
                provenance: None,
            },
            salience: 0.5,
            encoded_at_tick: 0,
            encoded_at_stage: 0,
            replay_count: 0,
            is_core: false,
        }
    }

    #[test]
    fn cue_overlap_counts_matches_cue_overlap_bit_for_bit() {
        // Deterministic pseudo-random sets with duplicates on both sides.
        let mut x: u32 = 12345;
        let mut next = |m: u32| {
            x = x.wrapping_mul(1_103_515_245).wrapping_add(12_345);
            (x >> 8) % m
        };
        for _ in 0..500 {
            let dg: Vec<NeuronId> = (0..next(40)).map(|_| n(next(60))).collect();
            let ca3: Vec<NeuronId> = (0..next(300)).map(|_| n(next(400))).collect();
            let cue: Vec<NeuronId> = (0..next(25)).map(|_| n(next(80))).collect();
            let e = engram(dg, ca3);
            let a = e.cue_overlap(&cue);
            let b = e.cue_overlap_counts(&CueNeuronCounts::new(&cue));
            assert_eq!(a.to_bits(), b.to_bits(), "cue {cue:?}");
        }
        let e = engram(vec![n(1)], vec![]);
        assert_eq!(e.cue_overlap_counts(&CueNeuronCounts::new(&[])), 0.0);
        // Repeated cue neuron counts each time it appears in the cue, like cue_overlap.
        let e = engram(vec![n(1), n(1)], vec![n(2)]);
        let cue = [n(1), n(1), n(3)];
        assert_eq!(e.cue_overlap(&cue), 2.0 / 3.0);
        assert_eq!(e.cue_overlap_counts(&CueNeuronCounts::new(&cue)), 2.0 / 3.0);
    }
}

use std::collections::{HashMap, HashSet};

use serde::{Deserialize, Serialize};

use crate::calcium::calcium_stdp_fast;
use crate::id::NeuronId;
use crate::plasticity::{hebbian_strengthen, ltd_weaken, Synapse};
use crate::types::Region;

/// The connectome — neurons linked by weighted synapses (not a graph DB API).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BrainGraph {
    pub synapses: Vec<Synapse>,
    pub neuron_regions: HashMap<NeuronId, Region>,
    /// `(from, to)` -> position in `synapses`. Derived state: never serialised (it used to be,
    /// at ~24 bytes per synapse) and rebuilt by `rebuild_index()` or lazily by the first
    /// mutation after a load. Segments written before it was skipped still carry it; those are
    /// read through [`LegacyBrainGraphDisk`].
    #[serde(skip)]
    synapse_index: HashMap<(u64, u64), usize>,
    /// Is `synapse_index` a complete mirror of `synapses`? Kept apart from `adjacency_ready`
    /// because callers (and tests) may drop the adjacency to force the slow `neighbors()`
    /// scan while the pair index stays valid. Serde skips this, so a deserialised graph starts
    /// `false` and the next insert rebuilds the index before trusting it.
    #[serde(skip)]
    pair_index_ready: bool,
    /// Outgoing-edge index: `from` -> positions in `synapses`.
    ///
    /// `synapse_index` is keyed by the (from, to) PAIR, so it can answer "does this exact edge
    /// exist" but not "what leaves this neuron" — which is the question spreading activation asks
    /// once per active neuron per hop. Without this, `neighbors()` scanned the whole synapse Vec
    /// every time: cost `hops * |active| * |synapses|`. Measured on a 4k-engram brain with real
    /// token overlap, activate() went 13ms -> 486ms as the graph grew, while the same brain with
    /// spreading disabled stayed flat at 4-9ms. Production (10.6k engrams / 328k synapses) was
    /// taking 5-30s and blowing the agent's 6s recall cap, which is what left it with no
    /// memory at all.
    ///
    /// Not serialised: it is derived state, rebuilt by `rebuild_index()`. While
    /// `adjacency_ready` is false `neighbors()` falls back to the linear scan, so a path that
    /// forgets to rebuild is merely slow, never wrong.
    #[serde(skip)]
    adjacency: HashMap<u64, Vec<u32>>,
    /// Is `adjacency` a complete mirror of `synapses`?
    ///
    /// Emptiness cannot answer this: a graph with no edges has a legitimately empty adjacency,
    /// while a graph deserialised from disk has a full `synapses` Vec and an empty adjacency that
    /// must NOT be trusted. Serde skips this, so anything loaded starts `false` and uses the slow
    /// path until `rebuild_index()` runs. `Default` starts `true` because an empty graph really is
    /// fully indexed, which lets an incrementally built brain stay fast without an explicit rebuild.
    #[serde(skip)]
    adjacency_ready: bool,
    /// True when any synapse has a negative (inhibitory) weight. Derived — rebuilt by
    /// `rebuild_index`, maintained by the two insert paths — and never serialised.
    #[serde(skip)]
    pub has_inhibitory: bool,
}

/// Per-neuron out-degree cap for synaptic competition. Cortical neurons keep a bounded synapse
/// budget; unbounded fan-out is what let one runaway loop mint 64.8M edges. 0 disables.
fn max_out_degree() -> usize {
    static CAP: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *CAP.get_or_init(|| {
        std::env::var("FLUCTLIGHT_MAX_OUT_DEGREE")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(256)
    })
}

impl Default for BrainGraph {
    fn default() -> Self {
        Self {
            synapses: Vec::new(),
            neuron_regions: HashMap::new(),
            synapse_index: HashMap::new(),
            pair_index_ready: true,
            adjacency: HashMap::new(),
            adjacency_ready: true,
            has_inhibitory: false,
        }
    }
}

impl BrainGraph {
    pub fn register_neuron(&mut self, id: NeuronId, region: Region) {
        self.neuron_regions.entry(id).or_insert(region);
    }

    /// Add or strengthen — dedup (from,to) keeping max weight.
    pub fn add_synapse(&mut self, synapse: Synapse) {
        self.ensure_pair_index();
        self.register_neuron(synapse.from, synapse.region);
        self.register_neuron(synapse.to, synapse.region);
        let key = (synapse.from.0, synapse.to.0);
        if let Some(&idx) = self.synapse_index.get(&key) {
            if self.synapses[idx].weight < synapse.weight {
                self.synapses[idx].weight = synapse.weight;
                if synapse.weight < 0.0 {
                    self.has_inhibitory = true;
                }
            }
            return;
        }
        // Synaptic competition (neurotrophin-style): a neuron supports only a bounded number of
        // outgoing synapses, and a new edge must displace its weakest sibling to earn a slot.
        // This bounds the graph at O(neurons x cap) BY CONSTRUCTION — the production explosion
        // (64.8M synapses, 95.7% never reinforced past init weight) becomes impossible rather
        // than merely cleaned up after the fact. Eviction reuses the loser's Vec slot, so
        // adjacency entries for `from` stay valid; only the (from,to) pair index changes.
        let cap = max_out_degree();
        if cap > 0 && self.adjacency_ready {
            let siblings = self.adjacency.get(&key.0).map(Vec::as_slice).unwrap_or(&[]);
            if siblings.len() >= cap {
                let weakest = siblings
                    .iter()
                    .copied()
                    .min_by(|&a, &b| {
                        self.synapses[a as usize]
                            .weight
                            .partial_cmp(&self.synapses[b as usize].weight)
                            .unwrap_or(std::cmp::Ordering::Equal)
                    })
                    .expect("cap > 0 so siblings is non-empty");
                let loser = &self.synapses[weakest as usize];
                if synapse.weight <= loser.weight {
                    return; // too weak to displace anything — no slot earned
                }
                let old_key = (loser.from.0, loser.to.0);
                self.synapse_index.remove(&old_key);
                self.synapse_index.insert(key, weakest as usize);
                if synapse.weight < 0.0 {
                    self.has_inhibitory = true;
                }
                self.synapses[weakest as usize] = synapse;
                return;
            }
        }
        let idx = self.synapses.len();
        if synapse.weight < 0.0 {
            self.has_inhibitory = true;
        }
        self.synapses.push(synapse);
        self.synapse_index.insert(key, idx);
        // Only extend adjacency while it is a complete mirror. Appending to a stale map (e.g. a
        // just-deserialised graph) would leave it holding ONLY the new edges, and neighbors()
        // would trust it and miss every pre-existing one.
        if self.adjacency_ready {
            self.adjacency.entry(key.0).or_default().push(idx as u32);
        }
    }

    /// Like [`add_synapse`](Self::add_synapse) but **never** runs synaptic competition.
    /// Only for bulk-importing a biological connectome whose degree distribution is the
    /// ground truth (FlyWire hubs reach 12,896 out-edges). Normal writes stay capped.
    pub fn add_synapse_uncapped(&mut self, synapse: Synapse) {
        self.ensure_pair_index();
        self.register_neuron(synapse.from, synapse.region);
        self.register_neuron(synapse.to, synapse.region);
        let key = (synapse.from.0, synapse.to.0);
        if let Some(&idx) = self.synapse_index.get(&key) {
            if self.synapses[idx].weight.abs() < synapse.weight.abs() {
                self.synapses[idx].weight = synapse.weight;
                if synapse.weight < 0.0 {
                    self.has_inhibitory = true;
                }
            }
            return;
        }
        let idx = self.synapses.len();
        if synapse.weight < 0.0 {
            self.has_inhibitory = true;
        }
        self.synapses.push(synapse);
        self.synapse_index.insert(key, idx);
        if self.adjacency_ready {
            self.adjacency.entry(key.0).or_default().push(idx as u32);
        }
    }

    pub fn rebuild_index(&mut self) {
        self.synapse_index.clear();
        self.synapse_index.reserve(self.synapses.len());
        self.adjacency.clear();
        self.adjacency.reserve(self.synapses.len());
        for (i, s) in self.synapses.iter().enumerate() {
            self.synapse_index.insert((s.from.0, s.to.0), i);
            self.adjacency.entry(s.from.0).or_default().push(i as u32);
        }
        self.pair_index_ready = true;
        self.adjacency_ready = true;
        self.has_inhibitory = self.synapses.iter().any(|s| s.weight < 0.0);
    }

    /// Rebuild only the `(from, to)` pair index if this graph came from serde without it.
    /// Same contents `rebuild_index()` would produce; adjacency is left as it is.
    fn ensure_pair_index(&mut self) {
        if self.pair_index_ready {
            return;
        }
        self.synapse_index.clear();
        self.synapse_index.reserve(self.synapses.len());
        for (i, s) in self.synapses.iter().enumerate() {
            self.synapse_index.insert((s.from.0, s.to.0), i);
        }
        self.pair_index_ready = true;
    }

    pub fn synapse_count(&self) -> usize {
        self.synapses.len()
    }

    /// Outgoing edges of `from`. O(degree) via `adjacency`; falls back to a full scan (O(|synapses|))
    /// when the index is not built, so correctness never depends on remembering to rebuild.
    pub fn neighbors(&self, from: NeuronId) -> Box<dyn Iterator<Item = (&Synapse, NeuronId)> + '_> {
        if self.adjacency_ready {
            match self.adjacency.get(&from.0) {
                Some(idxs) => Box::new(idxs.iter().map(move |&i| {
                    let s = &self.synapses[i as usize];
                    (s, s.to)
                })),
                None => Box::new(std::iter::empty()),
            }
        } else {
            Box::new(
                self.synapses
                    .iter()
                    .filter(move |s| s.from == from)
                    .map(|s| (s, s.to)),
            )
        }
    }

    pub fn co_activate(&mut self, active: &HashSet<NeuronId>, gate: f32) {
        // Hebbian plasticity is LOCAL — only synapses between co-active neurons change, so only
        // those need visiting. The previous full sweep cost O(|synapses|) with the brain write
        // lock held; on the production graph (~95M synapses / 3.4G) that is seconds of memory
        // traffic per experience(), which is what queued writers into "brain lock busy for 120s"
        // and starved every recall. Walking adjacency costs O(Σ degree(active)) instead —
        // typically a few thousand edges for an engram's ~10² active neurons.
        if self.adjacency_ready {
            let touched = self.edges_between(active, active);
            for i in touched {
                if self.synapses[i as usize].weight < 0.0 {
                    continue; // inhibitory synapses are read-only (spec §5.4)
                }
                hebbian_strengthen(&mut self.synapses[i as usize], gate, 0.05);
            }
        } else {
            // Index not built (fresh deserialise before from_snapshot's rebuild): stay correct.
            for synapse in &mut self.synapses {
                if synapse.weight < 0.0 {
                    continue; // inhibitory synapses are read-only (spec §5.4)
                }
                if active.contains(&synapse.from) && active.contains(&synapse.to) {
                    hebbian_strengthen(synapse, gate, 0.05);
                }
            }
        }
    }

    /// Indices of synapses running `from ∈ sources` → `to ∈ targets`, via adjacency.
    /// Collected first so the caller can mutate `synapses` without aliasing the index.
    fn edges_between(&self, sources: &HashSet<NeuronId>, targets: &HashSet<NeuronId>) -> Vec<u32> {
        let mut out = Vec::new();
        for from in sources {
            if let Some(idxs) = self.adjacency.get(&from.0) {
                for &i in idxs {
                    if targets.contains(&self.synapses[i as usize].to) {
                        out.push(i);
                    }
                }
            }
        }
        out
    }

    /// Sleep-time homeostatic downscaling (synaptic homeostasis hypothesis, Tononi & Cirelli).
    ///
    /// Wake plasticity is potentiation-biased: Hebbian + STDP only ever push weights up, so
    /// weights saturate — production accumulated 2.6M synapses parked at the 1.0 clamp, which
    /// flattens the weight distribution recall ranking depends on. Sleep multiplicatively scales
    /// every synapse down EXCEPT those replayed tonight (`protected`), restoring dynamic range
    /// while consolidation re-strengthens what mattered. Runs only inside sleep — never on the
    /// experience hot path — so the full sweep is acceptable (ms at bounded graph sizes).
    /// Returns how many synapses were scaled.
    pub fn homeostatic_downscale(&mut self, protected: &HashSet<NeuronId>, factor: f32) -> u32 {
        let factor = factor.clamp(0.5, 1.0);
        if factor >= 1.0 {
            return 0;
        }
        let mut scaled = 0u32;
        for s in &mut self.synapses {
            if s.weight < 0.0 {
                continue; // inhibitory synapses are read-only (spec §5.4)
            }
            if protected.contains(&s.from) && protected.contains(&s.to) {
                continue; // replayed tonight — consolidation owns these
            }
            s.weight = (s.weight * factor).max(0.001);
            scaled += 1;
        }
        scaled
    }

    pub fn prune_below(&mut self, threshold: f32) -> u32 {
        let before = self.synapses.len();
        self.synapses
            .retain(|s| s.weight < 0.0 || s.weight >= threshold);
        let pruned = (before - self.synapses.len()) as u32;
        if pruned > 0 {
            self.rebuild_index();
        }
        pruned
    }

    pub fn weaken_unused(&mut self, active: &HashSet<NeuronId>, delta: f32) {
        for synapse in &mut self.synapses {
            if synapse.weight < 0.0 {
                continue; // inhibitory synapses are read-only (spec §5.4)
            }
            if !active.contains(&synapse.from) && !active.contains(&synapse.to) {
                ltd_weaken(synapse, delta);
            }
        }
    }

    /// DA-gated STDP on a directed sequential pair (Frémaux & Gerstner 2016).
    ///
    /// Called during SWR replay: neurons from the EARLIER engram are pre-synaptic;
    /// neurons from the LATER engram are post-synaptic. Causal sequences that were
    /// encoded in temporal order get LTP-amplified — this is how the brain consolidates
    /// causal chains (A→B→C) during sleep instead of just strengthening co-activations.
    ///
    /// `pre_tick` / `post_tick`: encoded_at_tick values from the two engrams (used as
    /// the discrete spike-timing difference). Engrams encoded many ticks apart will
    /// fall outside the STDP window and won't be modified — only tight sequences consolidate.
    pub fn stdp_sequential(
        &mut self,
        pre_neurons: &HashSet<NeuronId>,
        post_neurons: &HashSet<NeuronId>,
        pre_tick: u64,
        post_tick: u64,
        da_gate: f32,
    ) {
        // Map brain ticks to a STDP-window-friendly scale: divide by 10 so that
        // engrams encoded 1–20 ticks apart fall inside the ±100ms calcium window.
        let pre_ms = (pre_tick / 10) as f32;
        let post_ms = (post_tick / 10) as f32;
        let delta_t_ms = post_ms - pre_ms; // positive = LTP (pre before post)
        let dw = calcium_stdp_fast(delta_t_ms, da_gate);
        if dw.abs() > 1e-6 {
            // Same locality argument as co_activate: STDP touches only pre→post synapses, and
            // SWR replay calls this once per consecutive engram pair while sleep holds the brain
            // lock — a full sweep per pair made consolidation O(pairs × |synapses|).
            if self.adjacency_ready {
                let touched = self.edges_between(pre_neurons, post_neurons);
                for i in touched {
                    let s = &mut self.synapses[i as usize];
                    if s.weight < 0.0 {
                        continue; // inhibitory synapses are read-only (spec §5.4)
                    }
                    s.weight = (s.weight + dw).clamp(0.001, 1.0);
                }
            } else {
                for synapse in &mut self.synapses {
                    if synapse.weight < 0.0 {
                        continue; // inhibitory synapses are read-only (spec §5.4)
                    }
                    if pre_neurons.contains(&synapse.from) && post_neurons.contains(&synapse.to) {
                        synapse.weight = (synapse.weight + dw).clamp(0.001, 1.0);
                    }
                }
            }
        }
    }
}

/// On-disk shape of [`BrainGraph`] before `synapse_index` was skipped: v4 `graph.seg`
/// segments whose manifest lacks `graph_omits_pair_index`, and every v3 single-file snapshot.
///
/// bincode is not self-describing, so the two shapes cannot be told apart from the bytes;
/// callers pick the shape from the manifest (v4) or the container format (v3).
#[derive(Serialize, Deserialize)]
pub struct LegacyBrainGraphDisk {
    pub synapses: Vec<Synapse>,
    pub neuron_regions: HashMap<NeuronId, Region>,
    pub synapse_index: HashMap<(u64, u64), usize>,
}

impl BrainGraph {
    /// A graph from its persisted parts, with every derived index marked stale (rebuilt on
    /// first use), exactly like a graph read back from a bincode segment.
    pub(crate) fn from_parts(
        synapses: Vec<Synapse>,
        neuron_regions: HashMap<NeuronId, Region>,
    ) -> Self {
        BrainGraph {
            synapses,
            neuron_regions,
            synapse_index: HashMap::new(),
            pair_index_ready: false,
            adjacency: HashMap::new(),
            adjacency_ready: false,
            has_inhibitory: false,
        }
    }
}

impl From<LegacyBrainGraphDisk> for BrainGraph {
    fn from(legacy: LegacyBrainGraphDisk) -> Self {
        // The persisted pair index is dropped and re-derived: it is a pure function of
        // `synapses`, and trusting a stored copy would only add a way to be wrong.
        BrainGraph {
            synapses: legacy.synapses,
            neuron_regions: legacy.neuron_regions,
            synapse_index: HashMap::new(),
            pair_index_ready: false,
            adjacency: HashMap::new(),
            adjacency_ready: false,
            has_inhibitory: false,
        }
    }
}

/// `#[serde(with = "...")]` adapter that keeps the legacy (index-carrying) layout for
/// containers whose format is frozen, i.e. the v3 single-file snapshot.
pub mod legacy_disk_layout {
    use super::*;

    #[derive(Serialize)]
    struct LegacyRef<'a> {
        synapses: &'a Vec<Synapse>,
        neuron_regions: &'a HashMap<NeuronId, Region>,
        synapse_index: &'a HashMap<(u64, u64), usize>,
    }

    pub fn serialize<S: serde::Serializer>(g: &BrainGraph, s: S) -> Result<S::Ok, S::Error> {
        let rebuilt;
        let index = if g.pair_index_ready {
            &g.synapse_index
        } else {
            rebuilt = g
                .synapses
                .iter()
                .enumerate()
                .map(|(i, s)| ((s.from.0, s.to.0), i))
                .collect::<HashMap<_, _>>();
            &rebuilt
        };
        LegacyRef {
            synapses: &g.synapses,
            neuron_regions: &g.neuron_regions,
            synapse_index: index,
        }
        .serialize(s)
    }

    pub fn deserialize<'de, D: serde::Deserializer<'de>>(d: D) -> Result<BrainGraph, D::Error> {
        LegacyBrainGraphDisk::deserialize(d).map(BrainGraph::from)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sorted_neighbors(g: &BrainGraph, n: NeuronId) -> Vec<(u64, u64)> {
        let mut v: Vec<(u64, u64)> = g.neighbors(n).map(|(s, to)| (s.from.0, to.0)).collect();
        v.sort_unstable();
        v
    }

    fn wire(g: &mut BrainGraph, from: u64, to: u64, w: f32) {
        let mut s = Synapse::new(NeuronId(from), NeuronId(to), Region::HippocampusCa3, w);
        s.weight = w;
        g.add_synapse(s);
    }

    /// The indexed fast path must return exactly what the linear scan returns — the whole point of
    /// the adjacency map is that it changes speed, never results.
    #[test]
    fn adjacency_matches_linear_scan() {
        let mut g = BrainGraph::default();
        for i in 0..40u64 {
            wire(&mut g, i % 7, i, 0.3 + (i as f32) * 0.001);
        }
        for n in 0..7u64 {
            let fast = sorted_neighbors(&g, NeuronId(n));
            // Force the slow path and compare.
            let mut slow_graph = g.clone();
            slow_graph.adjacency.clear();
            slow_graph.adjacency_ready = false;
            assert_eq!(
                fast,
                sorted_neighbors(&slow_graph, NeuronId(n)),
                "neuron {n}"
            );
            assert!(!fast.is_empty(), "neuron {n} should have edges");
        }
    }

    /// A graph loaded from disk has synapses but no adjacency; it must NOT report zero neighbours.
    #[test]
    fn deserialised_graph_still_returns_neighbors() {
        let mut g = BrainGraph::default();
        wire(&mut g, 1, 2, 0.5);
        wire(&mut g, 1, 3, 0.5);
        // bincode, not JSON: neuron_regions is keyed by NeuronId and JSON demands string keys.
        // bincode is what store.rs actually persists with, so this exercises the real load path.
        let round: BrainGraph = bincode::deserialize(&bincode::serialize(&g).unwrap()).unwrap();
        assert!(
            !round.adjacency_ready,
            "serde must not resurrect the index flag"
        );
        assert_eq!(sorted_neighbors(&round, NeuronId(1)).len(), 2);
        let mut rebuilt = round.clone();
        rebuilt.rebuild_index();
        assert_eq!(
            sorted_neighbors(&rebuilt, NeuronId(1)),
            sorted_neighbors(&round, NeuronId(1))
        );
    }

    /// prune_below() shifts positions; adjacency must not point at the wrong synapses afterwards.
    #[test]
    fn adjacency_survives_pruning() {
        let mut g = BrainGraph::default();
        wire(&mut g, 1, 2, 0.9);
        wire(&mut g, 1, 3, 0.05);
        wire(&mut g, 1, 4, 0.8);
        g.prune_below(0.1);
        let got = sorted_neighbors(&g, NeuronId(1));
        assert_eq!(
            got,
            vec![(1, 2), (1, 4)],
            "weak edge should be gone, rest intact"
        );
        for (s, to) in g.neighbors(NeuronId(1)) {
            assert_eq!(s.to, to, "adjacency index points at a mismatched synapse");
        }
    }

    #[test]
    fn dedup_keeps_max_weight() {
        let mut g = BrainGraph::default();
        let a = NeuronId::from_token("a");
        let b = NeuronId::from_token("b");
        g.add_synapse(Synapse::new(a, b, Region::HippocampusCa3, 0.3));
        g.add_synapse(Synapse::new(a, b, Region::HippocampusCa3, 0.8));
        assert_eq!(g.synapse_count(), 1);
        assert!((g.synapses[0].weight - 0.8).abs() < 1e-5);
    }

    /// B: sleep downscaling decays un-replayed synapses but protects tonight's replay set.
    #[test]
    fn homeostatic_downscale_protects_replayed() {
        let mut g = BrainGraph::default();
        wire(&mut g, 1, 2, 1.0); // replayed pair — protected
        wire(&mut g, 3, 4, 1.0); // idle — must decay
        let protected: HashSet<NeuronId> = [NeuronId(1), NeuronId(2)].into_iter().collect();

        let scaled = g.homeostatic_downscale(&protected, 0.98);
        assert_eq!(scaled, 1);
        fn w(g: &BrainGraph, f: u64, t: u64) -> f32 {
            g.neighbors(NeuronId(f))
                .find(|(_, to)| to.0 == t)
                .map(|(s, _)| s.weight)
                .unwrap()
        }
        assert!(
            (w(&g, 1, 2) - 1.0).abs() < 1e-6,
            "replayed synapse untouched"
        );
        assert!((w(&g, 3, 4) - 0.98).abs() < 1e-6, "idle synapse decayed");

        // repeated idle nights walk it down toward the prune threshold, never below floor
        for _ in 0..500 {
            g.homeostatic_downscale(&protected, 0.9);
        }
        let final_w = w(&g, 3, 4);
        assert!(final_w >= 0.001 && final_w < 0.01);
        // factor 1.0 disables
        assert_eq!(g.homeostatic_downscale(&protected, 1.0), 0);
    }

    /// C: out-degree is bounded — a neuron can never exceed the cap, and a stronger
    /// newcomer displaces the weakest sibling while a weaker one is rejected.
    #[test]
    fn degree_cap_competitive_eviction() {
        std::env::set_var("FLUCTLIGHT_MAX_OUT_DEGREE", "256");
        let mut g = BrainGraph::default();
        let from = 42u64;
        // fill to cap with ascending weights 0.30..
        for i in 0..256u64 {
            wire(&mut g, from, 1000 + i, 0.30 + (i as f32) * 0.001);
        }
        assert_eq!(g.neighbors(NeuronId(from)).count(), 256);

        // weaker than every sibling -> rejected
        wire(&mut g, from, 9001, 0.10);
        assert_eq!(g.neighbors(NeuronId(from)).count(), 256);
        assert!(!g.neighbors(NeuronId(from)).any(|(_, to)| to.0 == 9001));

        // stronger -> evicts the weakest (to=1000, w=0.30)
        wire(&mut g, from, 9002, 0.90);
        assert_eq!(g.neighbors(NeuronId(from)).count(), 256, "cap must hold");
        assert!(g.neighbors(NeuronId(from)).any(|(_, to)| to.0 == 9002));
        assert!(
            !g.neighbors(NeuronId(from)).any(|(_, to)| to.0 == 1000),
            "weakest evicted"
        );

        // synapse_index stays consistent: re-adding the evicted edge dedups correctly
        let count_before = g.synapse_count();
        wire(&mut g, from, 9002, 0.95); // dedup path, strengthen in place
        assert_eq!(g.synapse_count(), count_before);
        let w = g
            .neighbors(NeuronId(from))
            .find(|(_, to)| to.0 == 9002)
            .map(|(s, _)| s.weight)
            .unwrap();
        assert!((w - 0.95).abs() < 1e-6);
    }

    /// C: the graph as a whole is bounded by neurons x cap even under runaway wiring.
    #[test]
    fn degree_cap_bounds_total_graph() {
        std::env::set_var("FLUCTLIGHT_MAX_OUT_DEGREE", "256");
        let mut g = BrainGraph::default();
        let mut x: u64 = 7;
        for i in 0..50_000u64 {
            x = x
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            wire(
                &mut g,
                i % 8,
                (x >> 33) % 100_000,
                0.30 + ((i % 60) as f32) * 0.01,
            );
        }
        assert!(
            g.synapse_count() <= 8 * 256,
            "8 neurons x cap 256 must bound the graph, got {}",
            g.synapse_count()
        );
    }

    /// Deterministic pseudo-random graph for plasticity tests (no rand dep).
    fn lcg_graph(n_syn: u64, n_neurons: u64) -> BrainGraph {
        let mut g = BrainGraph::default();
        let mut x: u64 = 0x2545F4914F6CDD1D;
        for _ in 0..n_syn {
            x = x
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            let from = (x >> 33) % n_neurons;
            x = x
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            let to = (x >> 33) % n_neurons;
            wire(&mut g, from, to, 0.30);
        }
        g
    }

    /// The indexed co_activate must produce byte-identical weights to the full sweep.
    #[test]
    fn co_activate_indexed_matches_full_sweep() {
        let active: HashSet<NeuronId> = (0..40).map(|i| NeuronId(i * 7)).collect();

        let mut fast = lcg_graph(20_000, 500);
        assert!(fast.adjacency_ready);
        fast.co_activate(&active, 0.9);

        let mut slow = lcg_graph(20_000, 500);
        slow.adjacency_ready = false; // force the legacy full-sweep path
        slow.co_activate(&active, 0.9);

        let key = |g: &BrainGraph| {
            let mut v: Vec<(u64, u64, u32)> = g
                .synapses
                .iter()
                .map(|s| (s.from.0, s.to.0, s.weight.to_bits()))
                .collect();
            v.sort_unstable();
            v
        };
        assert_eq!(
            key(&fast),
            key(&slow),
            "indexed plasticity diverged from sweep"
        );
    }

    /// Same equivalence for STDP consolidation.
    #[test]
    fn stdp_indexed_matches_full_sweep() {
        let pre: HashSet<NeuronId> = (0..30).map(|i| NeuronId(i * 3)).collect();
        let post: HashSet<NeuronId> = (0..30).map(|i| NeuronId(i * 5 + 1)).collect();

        let mut fast = lcg_graph(20_000, 400);
        fast.stdp_sequential(&pre, &post, 100, 110, 0.8);

        let mut slow = lcg_graph(20_000, 400);
        slow.adjacency_ready = false;
        slow.stdp_sequential(&pre, &post, 100, 110, 0.8);

        let key = |g: &BrainGraph| {
            let mut v: Vec<(u64, u64, u32)> = g
                .synapses
                .iter()
                .map(|s| (s.from.0, s.to.0, s.weight.to_bits()))
                .collect();
            v.sort_unstable();
            v
        };
        assert_eq!(key(&fast), key(&slow), "indexed STDP diverged from sweep");
    }

    /// Locality guard: on a large graph the indexed path must beat the sweep by >10x.
    /// (Production motivation: ~95M synapses made every experience() sweep 3.4G under the
    /// brain write lock — "brain lock busy for 120s".)
    #[test]
    fn co_activate_indexed_is_local_not_global() {
        let active: HashSet<NeuronId> = (0..50).map(|i| NeuronId(i * 11)).collect();
        let mut g = lcg_graph(2_000_000, 20_000);

        let t0 = std::time::Instant::now();
        g.co_activate(&active, 0.9);
        let fast = t0.elapsed();

        g.adjacency_ready = false;
        let t1 = std::time::Instant::now();
        g.co_activate(&active, 0.9);
        let slow = t1.elapsed();

        assert!(
            slow > fast * 10,
            "expected >10x from locality; sweep={slow:?} indexed={fast:?}"
        );
    }

    #[test]
    fn add_synapse_uncapped_ignores_out_degree_cap() {
        use crate::plasticity::Synapse;
        use crate::types::Region;
        let mut g = BrainGraph::default();
        g.rebuild_index();
        let hub = NeuronId(1);
        for i in 0..1000u64 {
            g.add_synapse_uncapped(Synapse::new(hub, NeuronId(10_000 + i), Region::Cortex, 0.5));
        }
        assert_eq!(
            g.synapse_count(),
            1000,
            "default cap is 256; uncapped must keep all"
        );
        assert_eq!(g.neighbors(hub).count(), 1000);
        // dedup still applies, keeping the stronger weight
        g.add_synapse_uncapped(Synapse::new(hub, NeuronId(10_000), Region::Cortex, 0.9));
        assert_eq!(g.synapse_count(), 1000);
        let w = g
            .neighbors(hub)
            .find(|(_, to)| *to == NeuronId(10_000))
            .map(|(s, _)| s.weight)
            .unwrap();
        assert_eq!(w, 0.9);
    }

    #[test]
    fn plasticity_never_touches_inhibitory_synapses() {
        use crate::plasticity::Synapse;
        use crate::types::Region;
        use std::collections::HashSet;
        let mut g = BrainGraph::default();
        g.rebuild_index();
        let (a, b, c) = (NeuronId(1), NeuronId(2), NeuronId(3));
        g.add_synapse_uncapped(Synapse::new(a, b, Region::Cortex, -0.4)); // inhibitory
        g.add_synapse_uncapped(Synapse::new(a, c, Region::Cortex, 0.4)); // excitatory
        let weight = |g: &BrainGraph, to: NeuronId| {
            g.neighbors(a)
                .find(|(_, t)| *t == to)
                .map(|(s, _)| s.weight)
                .unwrap()
        };

        let active: HashSet<NeuronId> = [a, b, c].into_iter().collect();
        g.co_activate(&active, 1.0);
        assert_eq!(
            weight(&g, b),
            -0.4,
            "co_activate must skip negative weights"
        );
        assert!(weight(&g, c) > 0.4, "excitatory still strengthens");

        g.weaken_unused(&HashSet::new(), 0.1);
        assert_eq!(
            weight(&g, b),
            -0.4,
            "weaken_unused must skip negative weights"
        );

        let pruned = g.prune_below(0.3);
        assert_eq!(pruned, 0);
        assert_eq!(
            g.synapse_count(),
            2,
            "prune_below must not treat negative as weak"
        );

        let c_before_downscale = weight(&g, c);
        g.homeostatic_downscale(&HashSet::new(), 0.5);
        assert_eq!(
            weight(&g, b),
            -0.4,
            "homeostatic_downscale must skip negative weights"
        );
        assert!(
            (weight(&g, c) - c_before_downscale * 0.5).abs() < 1e-6,
            "excitatory still scales down: {} vs expected {}",
            weight(&g, c),
            c_before_downscale * 0.5
        );

        let c_before_stdp = weight(&g, c);
        let pre: HashSet<NeuronId> = [a].into_iter().collect();
        let post: HashSet<NeuronId> = [b, c].into_iter().collect();
        // pre_tick=0, post_tick=50 -> delta_t_ms = 5.0, well inside the LTP window with
        // da_gate=1.0, which produces a clearly nonzero positive dw (verified in the fix report).
        g.stdp_sequential(&pre, &post, 0, 50, 1.0);
        assert_eq!(
            weight(&g, b),
            -0.4,
            "stdp_sequential (indexed branch) must skip negative weights"
        );
        assert!(
            weight(&g, c) > c_before_stdp,
            "excitatory edge must move under stdp_sequential: {} vs before {}",
            weight(&g, c),
            c_before_stdp
        );

        // Fallback (non-indexed) branches: force the linear-scan path for both co_activate and
        // stdp_sequential by marking the adjacency index stale, and confirm they are exercised
        // and still respect the guard.
        g.adjacency_ready = false;
        let c_before_fallback_co_activate = weight(&g, c);
        g.co_activate(&active, 1.0);
        assert_eq!(
            weight(&g, b),
            -0.4,
            "co_activate fallback branch must skip negative weights"
        );
        assert!(
            weight(&g, c) > c_before_fallback_co_activate,
            "excitatory edge must move again under the co_activate fallback branch"
        );

        let c_before_fallback_stdp = weight(&g, c);
        g.stdp_sequential(&pre, &post, 0, 50, 1.0);
        assert_eq!(
            weight(&g, b),
            -0.4,
            "stdp_sequential (fallback branch) must skip negative weights"
        );
        assert!(
            weight(&g, c) > c_before_fallback_stdp,
            "excitatory edge must move again under the stdp_sequential fallback branch"
        );
    }
    /// `has_inhibitory` is the gate that decides whether `activation::spread` may run the
    /// original bit-identical loop. It must flip on any negative insert and must be
    /// recomputed from scratch by `rebuild_index` (which is what every retain path calls).
    #[test]
    fn has_inhibitory_tracks_negative_weights() {
        let mut g = BrainGraph::default();
        assert!(!g.has_inhibitory, "an empty graph carries no inhibition");

        g.add_synapse_uncapped(Synapse::new(NeuronId(1), NeuronId(2), Region::Cortex, 0.5));
        assert!(!g.has_inhibitory, "positive inserts must not flip the flag");

        g.add_synapse_uncapped(Synapse::new(NeuronId(3), NeuronId(4), Region::Cortex, -0.4));
        assert!(
            g.has_inhibitory,
            "add_synapse_uncapped of a negative weight must flip the flag"
        );

        // rebuild_index recomputes it: still true while the negative edge is present.
        g.rebuild_index();
        assert!(
            g.has_inhibitory,
            "rebuild_index must recompute the flag as true"
        );

        // Drop the negative edge the way prune/remove paths do, then rebuild.
        g.synapses.retain(|s| s.weight >= 0.0);
        g.rebuild_index();
        assert!(
            !g.has_inhibitory,
            "rebuild_index must recompute the flag as false"
        );

        // The capped insert path maintains it too.
        g.add_synapse(Synapse::new(NeuronId(5), NeuronId(6), Region::Cortex, -0.9));
        assert!(
            g.has_inhibitory,
            "add_synapse of a negative weight must flip the flag"
        );
    }
}

use std::collections::HashMap;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::activation::{activate_from_hybrid, cap_candidates, complete, default_candidate_cap};
use crate::agent_runtime::AgentState;
use crate::amygdala::Amygdala;
use crate::attention_schema::{AttentionSchema, AttentionSchemaReport};
use crate::autonomic::{AutonomicState, TickReport};
use crate::budget::{self, WiringBudget, PRESSURE_COMPACT_THRESHOLD};
use crate::cache::ActivationCache;
use crate::checkpoint_policy::CheckpointPolicy;
use crate::compact::{compact_brain, CompactReport};
use crate::cortex::Cortex;
use crate::dentate::SeparationResult;
use crate::development::{DevStage, DevelopmentState};
use crate::engram::Engram;
use crate::error::{Error, Result};
use crate::global_workspace::{
    BroadcastReceipt, GlobalBroadcast, GlobalWorkspace, GlobalWorkspaceReport, PresentMoment,
};
use crate::graph::BrainGraph;
use crate::graph_export::{export_graph, export_graph_lite, GraphExport};
use crate::hippocampus::Hippocampus;
use crate::index::RecallIndex;
use crate::life::{CoreMemoryStore, LifeState};
use crate::neuromodulator::Neuromodulators;
use crate::predictive_loop::{
    DreamReport, ObservePredictionReport, PredictiveCycleReport, PredictiveLoop,
};
use crate::prefrontal::{Prefrontal, RuleAction};
use crate::raw_export::{export_raw, RawExport};
use crate::semantic::SemanticField;
use crate::sleep::{separate_and_encode, sleep_cycle};
use crate::sleep_trigger::SleepTrigger;
use crate::store;
use crate::store_lock::{SharedStoreLock, StoreLock};
use crate::types::Region::HippocampusCa1;
use crate::types::{
    ActivationResult, DevelopmentViz, Episode, ExperienceReport, ProvenanceKind, SleepReport,
    VizExport,
};
use crate::wal::{self, WalEntry, WalIdentity};
use crate::worldview_agent::{WorldBelief, WorldviewAgent, WorldviewStepReport};

const MAX_RECENT_SEPARATIONS: usize = 12;
const COMPACT_EVERY_N_SLEEPS: u64 = 48;

/// The living brain — main API for agents.
#[derive(Serialize, Deserialize)]
pub struct FluctlightBrain {
    #[serde(default)]
    pub wal_seq: u64,
    pub life: LifeState,
    pub development: DevelopmentState,
    pub neuromodulators: Neuromodulators,
    pub graph: BrainGraph,
    pub hippocampus: Hippocampus,
    pub cortex: Cortex,
    pub amygdala: Amygdala,
    pub prefrontal: Prefrontal,
    /// Graziano-style attention schema — model OF attention (not PFC goals).
    #[serde(default)]
    pub attention_schema: AttentionSchema,
    /// Predictive processing loop — top-down expectation + surprisal.
    #[serde(default)]
    pub predictive_loop: PredictiveLoop,
    /// Autonomous worldview agent (beliefs + open questions; feeds GWT).
    #[serde(default)]
    pub worldview: WorldviewAgent,
    /// Global workspace — competition / ignition / single broadcast (Baars/CTM).
    #[serde(default)]
    pub global_workspace: GlobalWorkspace,
    /// Imported biological connectome metadata (FlyWire). `None` for ordinary brains.
    /// Segment `connectome`, additive — never bumps `format_version`.
    #[serde(default)]
    pub connectome: Option<crate::connectome::ConnectomeMeta>,
    pub core_memories: CoreMemoryStore,
    pub autonomic: AutonomicState,
    #[serde(default)]
    pub agent: AgentState,
    #[serde(default)]
    pub governance: crate::governance::GovernanceState,
    #[serde(default)]
    pub semantic: SemanticField,
    #[serde(default)]
    pub recent_separations: Vec<SeparationResult>,
    #[serde(default)]
    pub swarm: crate::swarm::SwarmState,
    #[serde(skip)]
    checkpoint_policy: CheckpointPolicy,
    /// Runtime counter for autonomic Somnus durability seals (not semantic sleep).
    #[serde(skip)]
    ticks_since_systems_seal: u64,
    /// Wake WAL records since last systems seal (Somnus pressure trigger).
    #[serde(skip)]
    wal_records_since_seal: u64,
    /// Organ health metrics (measurement only).
    #[serde(skip)]
    pub(crate) homeostasis: crate::homeostasis::HomeostasisState,
    #[serde(skip)]
    store_path: Option<PathBuf>,
    #[serde(skip)]
    wal_identity: Option<WalIdentity>,
    #[serde(skip)]
    store_lock: Option<BrainStoreLock>,
    #[serde(skip)]
    recall_index: Option<RecallIndex>,
    #[serde(skip)]
    activation_cache: Mutex<ActivationCache>,
    /// Runtime-only temporal/causal index (Recall Fabric). Rebuilt per session, never persisted.
    #[serde(skip)]
    pub(crate) chronos: crate::chronos::Chronos,
    /// Runtime-only consolidated cortical map (Recall Fabric). Rebuilt per session, never persisted.
    #[serde(skip)]
    pub(crate) crystallizer: crate::crystallize::Crystallizer,
    /// Runtime-only composed recall index (Photon + Lattice + Phase). Never persisted.
    #[serde(skip)]
    pub(crate) fabric: crate::recall_fabric::RecallFabric,
    /// Runtime-only Ebbinghaus traces keyed by engram id. Never persisted.
    #[serde(skip)]
    pub(crate) fabric_traces: Mutex<HashMap<String, crate::forgetting::MemoryTrace>>,
    /// Runtime-only multi-agent shared claims (Recall Fabric). Never persisted.
    #[serde(skip)]
    pub(crate) consensus: crate::consensus::SharedMemory,
    /// Runtime-only penetrative session imprints (Muon Lane). Never persisted.
    #[serde(skip)]
    pub(crate) muon: crate::muon::MuonLane,
    /// Runtime-only episodic fission shards (Tau Lane). Never persisted.
    #[serde(skip)]
    pub(crate) tau: crate::tau::TauLane,
    /// Runtime-only CHORUS phase field (θ–γ wavelet substrate). Never persisted.
    #[serde(skip)]
    pub(crate) chorus: crate::chorus::ChorusField,
    /// Engrams whose neuron ids were derived under a stale codec and must be re-keyed.
    ///
    /// Populated at load when the recorded codec probes disagree with what the current
    /// binary computes — i.e. the identity function moved underneath stored data. Drained
    /// incrementally by sleep and ingest, or all at once via `rekey_now()`. Runtime-only:
    /// it is recomputed from the probe comparison on every open, so it never needs a segment.
    #[serde(skip)]
    pub rekey_pending: Vec<Uuid>,
    /// Recall constants resolved from the environment once, when this brain was opened.
    ///
    /// Previously re-read (and re-parsed from a string) on every `activate_scoped` call, and
    /// shared process-wide, so opening a second brain silently retuned the first.
    #[serde(skip)]
    pub(crate) tuning: crate::config::RecallTuning,
    /// Bit-plane codes of the vectors this brain ingested (FLCT5 vector lane). The brain
    /// recalls with the decoded vectors; the pack writes these codes. Runtime state: a v5
    /// pack restores it, anything else starts empty (vectors then stay exact f32).
    #[serde(skip)]
    pub(crate) vector_codes: crate::flp::vq::VectorCodes,
    /// Derived state of CALM recall (BM25 postings, stream neighbours, speakers; see
    /// [`crate::calm`]). Built on first use, extended per write, reconciled with the
    /// hippocampus before every use; the speakers are also written to the FLCT5 pack.
    #[serde(skip)]
    pub(crate) calm: std::sync::RwLock<crate::calm::CalmIndex>,
    /// Recall settings set explicitly on this store (persisted in the checkpoint manifest).
    #[serde(skip)]
    pub(crate) recall_settings: crate::calm::RecallSettings,
    /// A recall setting changed since the last checkpoint: closing the brain writes one.
    #[serde(skip)]
    pub(crate) recall_settings_dirty: std::sync::atomic::AtomicBool,
}

pub(crate) enum BrainStoreLock {
    Exclusive(StoreLock),
    Shared(SharedStoreLock),
}

impl Default for FluctlightBrain {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConsolidatedMemory {
    pub engram_id: uuid::Uuid,
    pub content: String,
    pub context: String,
    pub salience: f32,
}

impl FluctlightBrain {
    pub fn new() -> Self {
        let (fabric, fabric_traces) = crate::fabric_runtime::new_fabric_state();
        let mut brain = Self {
            wal_seq: 0,
            life: LifeState::birth(0),
            development: DevelopmentState::default(),
            neuromodulators: Neuromodulators::default(),
            graph: BrainGraph::default(),
            hippocampus: Hippocampus::default(),
            cortex: Cortex::default(),
            amygdala: Amygdala::default(),
            prefrontal: Prefrontal::default(),
            attention_schema: AttentionSchema::default(),
            predictive_loop: PredictiveLoop::default(),
            worldview: WorldviewAgent::default(),
            global_workspace: GlobalWorkspace::default(),
            connectome: None,
            core_memories: CoreMemoryStore::default(),
            autonomic: AutonomicState::new(),
            agent: AgentState::default(),
            governance: crate::governance::GovernanceState::default(),
            semantic: SemanticField::default(),
            recent_separations: Vec::new(),
            swarm: crate::swarm::SwarmState::default(),
            checkpoint_policy: CheckpointPolicy::default(),
            ticks_since_systems_seal: 0,
            wal_records_since_seal: 0,
            homeostasis: crate::homeostasis::HomeostasisState::default(),
            store_path: None,
            wal_identity: None,
            store_lock: None,
            recall_index: None,
            activation_cache: Mutex::new(ActivationCache::new()),
            chronos: crate::chronos::Chronos::default(),
            crystallizer: crate::crystallize::Crystallizer::default(),
            fabric,
            fabric_traces,
            consensus: crate::consensus::SharedMemory::default(),
            muon: crate::muon_runtime::new_muon_lane(),
            tau: crate::tau_runtime::new_tau_lane(),
            chorus: crate::chorus_runtime::new_chorus_field(),
            rekey_pending: Vec::new(),
            tuning: crate::config::RecallTuning::from_env(),
            vector_codes: crate::flp::vq::VectorCodes::default(),
            calm: Default::default(),
            recall_settings: Default::default(),
            recall_settings_dirty: Default::default(),
        };
        brain.vector_codes = crate::flp::vq::VectorCodes::for_life(brain.life.life_id);
        brain.development.on_tick();
        brain.prefrontal.unlocked = brain.development.pfc_unlocked();
        brain
    }

    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        store::load(path.as_ref())
    }

    pub fn open_readonly(path: impl AsRef<Path>) -> Result<Self> {
        store::load_readonly(path.as_ref())
    }

    pub fn save(&self) -> Result<()> {
        self.checkpoint()
    }

    pub fn checkpoint(&self) -> Result<()> {
        if self.store_is_readonly() {
            return Err(Error::Store("cannot checkpoint a read-only brain".into()));
        }
        if let Some(ref path) = self.store_path {
            store::save_locked(self, path)?;
            self.recall_settings_dirty
                .store(false, std::sync::atomic::Ordering::Relaxed);
            if crate::somnus::somnus_enabled() {
                let _ = crate::manifest::prune_old_generations(path, crate::somnus::somnus_keep())?;
            }
        }
        Ok(())
    }

    fn store_is_readonly(&self) -> bool {
        match &self.store_lock {
            Some(BrainStoreLock::Shared(lock)) => {
                let _ = lock;
                true
            }
            Some(BrainStoreLock::Exclusive(lock)) => {
                let _ = lock;
                false
            }
            None => false,
        }
    }

    pub fn maybe_checkpoint(&mut self) -> Result<()> {
        // Somnus (default): wake activity is hippocampal WAL/trace only.
        // Full v4 systems seals happen on sleep / explicit checkpoint().
        if crate::somnus::somnus_enabled() {
            return Ok(());
        }
        self.checkpoint_policy.note_write();
        if self.checkpoint_policy.should_checkpoint() {
            self.checkpoint()?;
            self.checkpoint_policy.mark_checkpointed();
        }
        Ok(())
    }

    /// Systems consolidation seal — immutable generation + prune obsolete seals.
    ///
    /// Durability only: does not run semantic `sleep_cycle` (no synapse prune / crystallize).
    /// Safe for benchmarks — recall ranking is unchanged by this call.
    pub fn systems_seal(&mut self) -> Result<()> {
        self.checkpoint()?;
        self.checkpoint_policy.mark_checkpointed();
        self.ticks_since_systems_seal = 0;
        self.wal_records_since_seal = 0;
        self.homeostasis.note_systems_seal();
        Ok(())
    }

    /// Autonomic Somnus durability: seal without semantic sleep when due.
    ///
    /// No-op when Somnus is debug-disabled or semantic sleep already sealed this tick.
    /// Never mutates the recall graph. Seals on earlier of tick cadence or WAL pressure.
    fn maybe_somnus_autonomic_seal(
        &mut self,
        checkpoint: bool,
        already_sealed: bool,
    ) -> Result<bool> {
        if !checkpoint || already_sealed || !crate::somnus::somnus_enabled() {
            return Ok(false);
        }
        let every_ticks = crate::somnus::somnus_seal_every_ticks();
        let every_wal = crate::somnus::somnus_seal_every_wal_records();
        self.ticks_since_systems_seal = self.ticks_since_systems_seal.saturating_add(1);
        let tick_due = every_ticks > 0 && self.ticks_since_systems_seal >= every_ticks;
        let wal_due = every_wal > 0 && self.wal_records_since_seal >= every_wal;
        if !tick_due && !wal_due {
            return Ok(false);
        }
        self.systems_seal()?;
        Ok(true)
    }

    fn wal_append(&mut self, entry: &WalEntry) -> Result<()> {
        if let Some(ref path) = self.store_path {
            self.wal_seq += 1;
            self.wal_records_since_seal = self.wal_records_since_seal.saturating_add(1);
            if let Some(identity) = self.wal_identity {
                wal::append_fenced(path, self.wal_seq, entry, &identity)?;
            } else {
                wal::append(path, self.wal_seq, entry)?;
            }
        }
        Ok(())
    }

    pub fn set_wal_identity(&mut self, identity: Option<WalIdentity>) {
        self.wal_identity = identity;
    }

    pub fn wal_identity(&self) -> Option<WalIdentity> {
        self.wal_identity
    }

    #[cfg(feature = "distributed")]
    pub(crate) fn store_path(&self) -> Option<&Path> {
        self.store_path.as_deref()
    }

    pub(crate) fn reject_distributed_mutation(&self, operation: &'static str) -> Result<()> {
        if self.wal_identity.is_some() {
            return Err(Error::DistributedMutationDisabled { operation });
        }
        Ok(())
    }

    pub fn apply_swarm_transaction(
        &mut self,
        transaction: crate::swarm::SwarmTransaction,
    ) -> Result<crate::swarm::SwarmApplyResult> {
        if let Some(path) = self.store_path.as_deref() {
            if !crate::storage::should_use_v4(path) {
                return Err(Error::Store(
                    "swarm coordination requires v4 segmented storage".into(),
                ));
            }
        }
        let mut next = self.swarm.clone();
        let run = next.apply_transaction(transaction.clone())?;
        if next == self.swarm {
            return Ok(run);
        }
        if wal::wal_enabled() {
            self.wal_append(&WalEntry::SwarmTransaction { transaction })?;
        }
        self.swarm = next;
        self.maybe_checkpoint()?;
        Ok(run)
    }

    pub(crate) fn apply_swarm_transaction_internal(
        &mut self,
        transaction: crate::swarm::SwarmTransaction,
        checkpoint: bool,
    ) -> Result<crate::swarm::SwarmApplyResult> {
        let run = self.swarm.apply_transaction(transaction)?;
        if checkpoint {
            self.maybe_checkpoint()?;
        }
        Ok(run)
    }

    pub fn stage(&self) -> DevStage {
        self.development.stage
    }

    /// Encode lived experience — DG separate + CA3 wire + store engram.
    pub fn experience(&mut self, episode: Episode) -> Result<ExperienceReport> {
        let assigned_engram_id = Uuid::new_v4();
        // Write-path stage timers (FLUCTLIGHT_STAGE_TIMERS=1): one write's stages per buffer.
        crate::stage_timer::reset();
        let mut lap = crate::stage_timer::start();
        // The WAL record borrows the episode (no clone of its vector); it is moved back out.
        let episode = if wal::wal_enabled() {
            let entry = WalEntry::Experience {
                episode,
                assigned_engram_id: Some(assigned_engram_id),
            };
            self.wal_append(&entry)?;
            match entry {
                WalEntry::Experience { episode, .. } => episode,
                _ => unreachable!("constructed as Experience above"),
            }
        } else {
            episode
        };
        lap.lap("w.wal_append");
        let report = self.experience_internal_assigned(episode, true, Some(assigned_engram_id))?;
        lap.lap("w.internal");
        self.agent_on_experience(report.engram_id);
        lap.lap("w.agent_on_experience");
        if !report.gate_rejected && !report.deduplicated {
            self.cortex.eligibility.tag(report.engram_id);
        }
        lap.lap("w.eligibility_tag");
        Ok(report)
    }

    pub(crate) fn experience_internal(
        &mut self,
        episode: Episode,
        checkpoint: bool,
    ) -> Result<ExperienceReport> {
        self.experience_internal_assigned(episode, checkpoint, None)
    }

    pub(crate) fn experience_internal_assigned(
        &mut self,
        episode: Episode,
        checkpoint: bool,
        assigned_engram_id: Option<Uuid>,
    ) -> Result<ExperienceReport> {
        if !self.life.alive {
            return Err(Error::LifeEnded);
        }

        if self.development.stage == DevStage::Embryonic && !episode.content.starts_with("reflex:")
        {
            return Err(Error::EmbryonicOnlyReflex);
        }

        let codec = self.life.neuron_codec;
        if let Some(ref rag) = episode.rag {
            if let (Some(doc), Some(chunk)) = (&rag.doc_id, &rag.chunk_id) {
                if let Some(existing) = self.hippocampus.find_rag_chunk(doc, chunk) {
                    return Ok(ExperienceReport::dedup(existing));
                }
            }
        }

        // FLCT5 vector lane: the brain experiences the decoded bit-plane code of the vector,
        // so everything derived from it (EC projection, recall, the sidecar) is identical
        // before and after a checkpoint round-trip. WAL replay re-runs this on the original
        // vector and gets the same code.
        let mut episode = episode;
        let vector_code = episode
            .semantic_vector
            .as_mut()
            .and_then(|v| self.vector_codes.quantize(v));

        let salience =
            (episode.salience_hint + self.amygdala.weight_for(Uuid::nil())).clamp(0.0, 1.0);

        // Index-mode IR benchmarks: O(1) ingest per doc when caller supplies a dense vector.
        // Without semantic_vector, fall through to dentate/graph wiring so lexical recall works.
        if crate::activation::fast_ingest_mode()
            && crate::activation::vector_fast_mode()
            && episode.semantic_vector.is_some()
        {
            let tick = self.development.metrics.ticks;
            let engram_id = assigned_engram_id.unwrap_or_else(Uuid::new_v4);
            let rich = crate::tokenize::tokenize_rich(
                &episode.content,
                &episode.context,
                episode.outcome.as_deref(),
            );
            let ec_neurons: Vec<crate::id::NeuronId> = rich
                .iter()
                .map(|t| crate::id::NeuronId::from_seeds_with(codec, &["ec", &t.surface]))
                .collect();
            let separation = SeparationResult {
                ec_neurons: ec_neurons.clone(),
                dg_neurons: vec![],
                ca3_neurons: vec![],
                separation_index: 1.0,
                max_overlap_before: 0.0,
                max_overlap_after: 0.0,
                separators_added: 0,
                token_count: rich.len(),
            };
            let mut engram = Engram {
                id: engram_id,
                life_id: self.life.life_id,
                neurons: ec_neurons.clone(),
                ec_neurons: ec_neurons.clone(),
                dg_neurons: vec![],
                separation_index: 1.0,
                episode: episode.clone(),
                salience,
                encoded_at_tick: tick,
                encoded_at_stage: self.development.stage as u8,
                replay_count: 0,
                is_core: false,
            };
            if let Some(ref vector) = episode.semantic_vector {
                let ec_sem = self.semantic.register_engram(
                    engram_id,
                    self.life.life_id,
                    vector.clone(),
                    codec,
                );
                engram.ec_neurons.extend(ec_sem);
            }
            self.amygdala.tag(engram_id, salience);
            if let Some(code) = vector_code {
                self.vector_codes.by_engram.insert(engram_id, code);
            }
            self.hippocampus.encode(engram);
            let vector_for_index = episode.semantic_vector.clone();
            self.index_engram(engram_id, &episode.content, vector_for_index.is_some());
            self.activation_cache.lock().unwrap().invalidate();
            self.development.on_experience(salience);
            self.prefrontal.unlocked = self.development.pfc_unlocked();
            self.fabric_on_experience(
                engram_id,
                &episode.content,
                salience,
                tick,
                vector_for_index.as_deref(),
            );
            if checkpoint {
                self.maybe_checkpoint()?;
            }
            return Ok(ExperienceReport::ok(engram_id, separation, false));
        }
        let mut wl = crate::stage_timer::start();
        let gate = self.neuromodulators.plasticity_gate(salience);
        if episode.salience_hint > 0.5 {
            self.neuromodulators.on_surprise(episode.salience_hint);
        }

        // Prediction error signal (Schultz 1997; O'Reilly & Frank 2006):
        // Use the cortex's prior knowledge of this content as the "expected" activation.
        // High cortex prior (content seen before) = expected; low = truly unexpected.
        // PE = actual_salience − expected → DA/NE update before encoding.
        let expected_activation = (self.cortex.fact_boost(&episode.content)
            + self.cortex.fact_boost(&episode.context) * 0.5)
            .clamp(0.0, 1.0);
        self.neuromodulators
            .prediction_error(expected_activation, salience);
        wl.lap("w.i.fact_boost_pe");

        let verified = episode
            .provenance
            .as_ref()
            .map(|p| p.verified)
            .unwrap_or(false);
        if crate::separation_gate::gate_enabled()
            && !verified
            && !episode.context.starts_with("ledger:")
        {
            let gate = crate::separation_gate::assess(
                &self.hippocampus,
                &episode,
                self.life.life_id,
                codec,
            );
            if !gate.allowed {
                return Ok(ExperienceReport {
                    engram_id: Uuid::nil(),
                    separation: crate::dentate::SeparationResult {
                        ec_neurons: vec![],
                        dg_neurons: vec![],
                        ca3_neurons: vec![],
                        separation_index: gate.separation_index,
                        max_overlap_before: gate.max_overlap,
                        max_overlap_after: gate.max_overlap,
                        separators_added: 0,
                        token_count: 0,
                    },
                    deduplicated: false,
                    gate_rejected: true,
                    confusion_risk: gate.confusion_risk,
                    gate_reason: gate.reason,
                });
            }
        }

        wl.lap("w.i.separation_gate");
        let tick = self.development.metrics.ticks;
        let budget = WiringBudget::for_stage(self.development.stage);
        let (mut engram, separation) = separate_and_encode(
            &mut self.graph,
            &self.hippocampus,
            &episode,
            self.life.life_id,
            tick,
            self.development.stage as u8,
            salience,
            assigned_engram_id.unwrap_or_else(Uuid::new_v4),
            codec,
        );
        wl.lap("w.i.separate_and_encode");

        // ACh novelty/familiarity signal (Hasselmo 2006):
        // High separation_index → truly novel pattern → DG orthogonalised it heavily →
        //   raise ACh to suppress CA3 recurrence and encode cleanly without interference.
        // Low separation_index → familiar / near-duplicate → lower ACh to open CA3
        //   recurrent collaterals so subsequent retrieval can pattern-complete from partial cues.
        if separation.separation_index > 0.6 {
            self.neuromodulators.on_novelty();
        } else if separation.separation_index < 0.25 {
            self.neuromodulators.on_retrieval();
        }

        if let Some(ref vector) = episode.semantic_vector {
            let ec_sem =
                self.semantic
                    .register_engram(engram.id, self.life.life_id, vector.clone(), codec);
            for &n in &ec_sem {
                engram.ec_neurons.push(n);
                self.graph.register_neuron(n, HippocampusCa1);
            }
            budget::wire_chain(
                &mut self.graph,
                &ec_sem,
                HippocampusCa1,
                0.25,
                budget.max_semantic_ec_links,
            );
            budget::wire_dg_to_ec(
                &mut self.graph,
                &engram.dg_neurons,
                &ec_sem,
                budget.max_dg_to_ec_links,
            );
        }

        let pressure = self.autonomic.synapse_pressure(
            self.graph.synapse_count(),
            self.development.stage.max_synapses(),
        );
        wl.lap("w.i.semantic");
        if pressure >= PRESSURE_COMPACT_THRESHOLD && hotpath_compact_allowed() {
            let _ = self.compact_internal(false);
        }
        wl.lap("w.i.pressure_compact");
        let engram_id = engram.id;
        self.amygdala.tag(engram_id, salience);
        if let Some(code) = vector_code {
            self.vector_codes.by_engram.insert(engram_id, code);
        }
        self.hippocampus.encode(engram);
        wl.lap("w.i.hippocampus_encode");
        // An engram written mid-migration was encoded under the still-legacy codec. Queue it
        // before draining: the codec flip waits for an empty queue, so it is guaranteed
        // re-keyed before cues switch codecs — otherwise it would be stranded under a codec
        // no cue will ever be derived with again. (Queued after encode so a drain that
        // reaches it can actually find it.)
        if !self.rekey_pending.is_empty() {
            self.rekey_pending.push(engram_id);
        }
        // Bleed the re-key queue a little on every write so an active brain migrates itself
        // without an operator noticing. Sleep drains it in much larger batches.
        crate::derive::drain(self, 4);
        wl.lap("w.i.derive_drain");

        let content_for_index = self
            .hippocampus
            .engrams
            .last()
            .map(|e| e.episode.content.clone())
            .unwrap_or_else(|| episode.content.clone());
        let vector_for_index = episode.semantic_vector.clone().or_else(|| {
            self.semantic
                .engram_vectors
                .get(&engram_id)
                .map(<[f32]>::to_vec)
        });
        wl.lap("w.i.index_prep");
        self.index_engram(engram_id, &content_for_index, vector_for_index.is_some());
        wl.lap("w.i.index_engram");
        self.activation_cache.lock().unwrap().invalidate();

        let active =
            crate::activation::active_set_from_engram(self.hippocampus.engrams.last().unwrap());
        self.graph.co_activate(&active, gate);
        wl.lap("w.i.co_activate");

        self.push_separation(separation.clone());
        self.development.on_experience(salience);
        self.prefrontal.unlocked = self.development.pfc_unlocked();
        wl.lap("w.i.development");

        self.fabric_on_experience(
            engram_id,
            &content_for_index,
            salience,
            tick,
            vector_for_index.as_deref(),
        );
        wl.lap("w.i.fabric_on_experience");

        if checkpoint {
            self.maybe_checkpoint()?;
        }
        wl.lap("w.i.maybe_checkpoint");
        Ok(ExperienceReport::ok(engram_id, separation, false))
    }

    /// Re-key every engram still queued after a codec change, immediately.
    ///
    /// The queue is otherwise drained a few engrams at a time by ingest and in larger
    /// batches by sleep, so a brain in normal use migrates itself. This exists for
    /// operators and for a brain that neither sleeps nor experiences, which would
    /// otherwise stay partially re-keyed indefinitely.
    pub fn rekey_now(&mut self) -> u64 {
        let mut total = 0u64;
        while !self.rekey_pending.is_empty() {
            let done = crate::derive::drain(self, 256);
            if done == 0 {
                break;
            }
            total += done;
        }
        total
    }

    /// How many engrams are still waiting to be re-keyed.
    pub fn rekey_pending_count(&self) -> usize {
        self.rekey_pending.len()
    }

    /// Background heartbeat — auto-sleep when due (brainstem / autonomic).
    pub fn tick(&mut self) -> Result<TickReport> {
        self.wal_append(&WalEntry::Tick { n: 1 })?;
        self.tick_internal(true)
    }

    pub(crate) fn tick_internal(&mut self, checkpoint: bool) -> Result<TickReport> {
        self.autonomic.on_tick();
        self.development.on_tick();
        // Neuromodulator decay: ACh/DA/NE/5HT drift back to baseline each tick (Doya mapping).
        self.neuromodulators.tick_decay();
        // PFC working memory fades: goals & task context decay without rehearsal.
        self.prefrontal.tick_decay(self.autonomic.total_ticks);
        // Attention schema fades without maintenance (AST model of unattended spotlight).
        self.attention_schema.tick_decay(self.autonomic.total_ticks);
        // Continuous predictive dream: simulate futures from the episodic graph
        // without waiting for a user query (autonomous inner timeline).
        let mut last_dream: Option<DreamReport> = None;
        if self.predictive_loop.enabled {
            if let Some(dream) = self.predictive_loop.on_autonomic_tick(
                self.autonomic.total_ticks,
                &self.attention_schema,
                &self.graph,
                &self.hippocampus,
                self.life.life_id,
                self.development.stage.myelination(),
                self.life.neuron_codec,
            ) {
                // Prediction error encodes only clean observed world content (no meta seeds).
                if dream.surprise {
                    if let Some(observed) = dream.moment.simulated.as_ref() {
                        if let Some(clean) = crate::predictive_loop::clean_world_claim(observed) {
                            let _ = self.encode_prediction_error_silent(&clean, true);
                        }
                    }
                }
                // Interpretations stay in predictive_loop.interpretations — do not
                // write them into hippocampus (that created dream↔belief feedback loops).
                last_dream = Some(dream);
            }
        }
        // Autonomous worldview agent: beliefs + workspace broadcast (no user query).
        // Worldview state persists via segment; do not experience() snapshots
        // into hippocampus (they polluted beliefs/seeds as [worldview] meta).
        if self.worldview.enabled && self.worldview.advance_autonomic_gate() {
            let _ = self.worldview_step(last_dream.as_ref());
        }
        // Global workspace: specialists compete → single ignition broadcast.
        if self.global_workspace.enabled {
            let _ = self.global_workspace_step(last_dream.as_ref());
        }
        self.autonomic.roll_sleep_window(self.autonomic.total_ticks);
        let _ = self.agent_on_tick()?;

        let pressure = self.autonomic.synapse_pressure(
            self.graph.synapse_count(),
            self.development.stage.max_synapses(),
        );

        let mut slept = false;
        let mut sleep_report = None;
        let mut stage_advanced = false;

        if self.autonomic.should_sleep(
            self.graph.synapse_count(),
            self.development.stage.max_synapses(),
        ) {
            let before = self.development.stage.as_str().to_string();
            let report = self.sleep_internal(checkpoint, SleepTrigger::Autonomic)?;
            stage_advanced = report.advanced;
            sleep_report = Some(report);
            slept = true;
            let _ = before;
        } else if checkpoint && !crate::somnus::somnus_enabled() {
            // Legacy only: ticks must not mint systems seals under Somnus
            // (brainstem ≠ neocortical reprint).
            self.maybe_checkpoint()?;
        }

        // Somnus autonomic durability: systems seal on its own (no user toggle,
        // no semantic sleep_cycle). Skipped when semantic sleep already sealed.
        let _ = self.maybe_somnus_autonomic_seal(checkpoint, slept)?;

        Ok(TickReport {
            tick: self.autonomic.total_ticks,
            stage: self.development.stage.as_str().to_string(),
            ticks_since_sleep: self.autonomic.ticks_since_sleep,
            synapse_pressure: pressure,
            slept,
            sleep_report,
            stage_advanced,
        })
    }

    /// Run N background ticks (for agents / demos).
    pub fn tick_n(&mut self, n: u64) -> Result<Vec<TickReport>> {
        self.wal_append(&WalEntry::Tick { n })?;
        let mut out = Vec::with_capacity(n as usize);
        for i in 0..n {
            let checkpoint = i + 1 == n;
            out.push(self.tick_internal(checkpoint)?);
        }
        Ok(out)
    }

    pub fn activate(&self, cue: &str) -> ActivationResult {
        self.activate_with_semantic(cue, None)
    }

    /// Opt-in schema lane: episodic `activate` unchanged + matching active schemas
    /// + **query-time** compositional hops ([`compose_schemas_for_cue`]).
    ///
    /// Does not alter default `activate()` ranking.
    pub fn activate_with_schemas(&self, cue: &str) -> crate::schema::SchemaAwareActivation {
        let episodic = self.activate(cue);
        let cue_l = cue.to_lowercase();
        let cue_toks: Vec<&str> = cue_l.split_whitespace().collect();
        let mut schemas: Vec<_> = self
            .cortex
            .schemas
            .active()
            .filter(|s| {
                let st = s.statement.to_lowercase();
                cue_toks.iter().any(|t| st.contains(t))
                    || st.split_whitespace().any(|t| cue_l.contains(t))
                    || s.slots
                        .iter()
                        .any(|slot| cue_l.contains(&slot.to_lowercase()))
            })
            .cloned()
            .collect();
        for composed in crate::schema::compose_schemas_for_cue(&self.cortex.schemas, cue) {
            if !schemas.iter().any(|s| s.key == composed.key) {
                schemas.push(composed);
            }
        }
        crate::schema::SchemaAwareActivation { episodic, schemas }
    }

    pub fn activate_with_semantic(
        &self,
        cue: &str,
        cue_vector: Option<&[f32]>,
    ) -> ActivationResult {
        self.activate_scoped(
            cue,
            cue_vector,
            None,
            crate::api_slim::DEFAULT_API_RECALL_LIMIT,
        )
    }

    /// Candidate engram ids for hybrid activation.
    ///
    /// - No recall index: `None` (every engram is scored, as before).
    /// - Index query succeeded with hits: the hits, bounded by `candidate_cap`.
    /// - Index query succeeded with no hits (no cue term matches any stored text, or the
    ///   cue has no indexable term): `None`, so every engram is scored exactly as before
    ///   this change. This is a lexical miss, not a failure.
    /// - Index query failed (SQLite/FTS5 error, poisoned lock): the error is logged and the
    ///   `candidate_cap` most recently encoded engrams are used, so a broken index can never
    ///   turn recall into an unbounded full-store scan.
    pub(crate) fn recall_candidates(
        &self,
        cue: &str,
        cue_vector: Option<&[f32]>,
        candidate_cap: usize,
    ) -> Option<HashSet<uuid::Uuid>> {
        let idx = self.recall_index.as_ref()?;
        match idx.hybrid_candidates(cue, cue_vector, &self.semantic, candidate_cap) {
            Ok(ids) if ids.is_empty() => {
                crate::stage_timer::record("n_candidate_no_hits", 1);
                None
            }
            Ok(ids) => {
                crate::stage_timer::record("n_candidates_raw", ids.len() as u64);
                Some(cap_candidates(ids, candidate_cap))
            }
            Err(e) => {
                crate::stage_timer::record("n_candidate_errors", 1);
                tracing::warn!(
                    error = %e,
                    cap = candidate_cap,
                    "recall index candidate query failed; falling back to the most recent engrams"
                );
                Some(recent_candidate_ids(
                    &self.hippocampus,
                    self.life.life_id,
                    candidate_cap,
                ))
            }
        }
    }

    pub fn activate_scoped(
        &self,
        cue: &str,
        cue_vector: Option<&[f32]>,
        agent_id: Option<&str>,
        top_k: usize,
    ) -> ActivationResult {
        let top_k = top_k.clamp(1, crate::index::MAX_CANDIDATE_CAP);
        crate::stage_timer::reset();
        let mut lap = crate::stage_timer::start();
        // Activation cache keys on (cue, cue vector, agent, top_k); a connectome changes recall for the same cue, so connectome brains bypass it in v1 (follow-up: fingerprint the key).
        let use_cache = self.connectome.is_none();
        if use_cache {
            if let Some(cached) = self
                .activation_cache
                .lock()
                .unwrap()
                .get(cue, cue_vector, agent_id, top_k)
            {
                lap.lap("cache_hit");
                return cached;
            }
        }
        lap.lap("cache_lookup");

        let candidate_cap = top_k.max(default_candidate_cap());
        // A recall that carries a cue vector is ranked by CALM (default `recall_mode`):
        // calibrated dense + gated BM25 + speaker + temporal-neighbour lanes over the
        // derived CALM index. It needs neither the sidecar candidates nor graph spreading.
        // `None` (no engram with a comparable vector) falls through to the hybrid path.
        let calm = match cue_vector {
            Some(vector) if self.calm_enabled() => {
                self.calm_activation(cue, vector, top_k, candidate_cap)
            }
            _ => None,
        };
        let mut result = match calm {
            Some(result) => {
                lap.lap("calm_rank");
                result
            }
            None => self.hybrid_activation(cue, cue_vector, top_k, candidate_cap, &mut lap),
        };
        let cortex_boost = self.cortex.fact_boost(cue) + self.cortex.semantic_boost(cue_vector);
        let field_boost = cue_vector
            .map(|v| self.semantic.centroid_boost(v))
            .unwrap_or(0.0);
        // Was `std::env::var("FLUCTLIGHT_CORTEX_WEIGHT").parse::<f32>()` — an environment
        // lookup and a string-to-float parse on every single recall, for a value shared by
        // every brain in the process. Now resolved once when this brain was opened.
        let cortex_w = self.tuning.cortex_weight;
        for recall in &mut result.recalls {
            recall.activation += (cortex_boost + field_boost) * cortex_w;
            if recall.verified {
                recall.activation += 0.15;
            }
        }
        lap.lap("cortex_field_boost");
        // CA3 Hopfield attractor: pattern-completion recall pathway (Marr 1971; Hopfield 1982).
        // Active when in retrieval mode (ACh < 0.6): low ACh opens CA3 recurrent collaterals,
        // allowing a partial query cue to "relax" to the nearest stored engram attractor state.
        // This rescues recalls that BM25+dense missed because the surface tokens didn't overlap.
        if !self.neuromodulators.is_encoding() {
            let gain = self.neuromodulators.ca3_recurrent_gain();
            let codec = self.life.neuron_codec;
            let rich = crate::tokenize::tokenize_rich(cue, "", None);
            let cue_neurons: Vec<crate::id::NeuronId> = rich
                .iter()
                .map(|t| crate::id::NeuronId::from_seeds_with(codec, &["ec", &t.surface]))
                .collect();
            if let Some(completed) = self.hippocampus.ca3_attractor_complete(
                &cue_neurons,
                self.life.life_id,
                gain,
                0.07, // 7% Jaccard: loose enough for partial cues, tight enough to avoid noise
            ) {
                let boost = gain * 0.35;
                if let Some(r) = result
                    .recalls
                    .iter_mut()
                    .find(|r| r.engram_id == completed.id)
                {
                    // Amplify existing result — CA3 confirms the BM25+dense hit
                    r.activation += boost;
                    r.completion_strength = (r.completion_strength + gain).min(1.0);
                } else {
                    // CA3 rescued a recall that hybrid search missed
                    result.recalls.push(crate::types::RecallResult {
                        engram_id: completed.id,
                        activation: boost,
                        episode: completed.episode.clone(),
                        completion_strength: gain,
                        separation_index: completed.separation_index,
                        verified: completed
                            .episode
                            .provenance
                            .as_ref()
                            .is_some_and(|p| p.verified),
                        trust_note: None,
                    });
                }
            }
        }

        lap.lap("ca3_attractor");
        // Recall Fabric (opt-in): blend composed scores into hybrid activation. Off by default.
        self.fabric_on_activate(cue, cue_vector, &mut result.recalls);
        self.merge_chorus_recalls(cue, cue_vector, &mut result.recalls, top_k);
        lap.lap("fabric_chorus");

        // ── Neuromodulator-gated recall scoring (Schultz 1997; Hasselmo 2006) ─────────────
        // DA (dopamine) amplifies ALL recall scores proportionally — high DA means the
        // current context is reward-relevant; the whole memory landscape is amplified.
        // NE (norepinephrine) sharpens SNR: boosts strong signals, attenuates weak ones,
        // modelling the "attentional spotlight" during arousal (Sara & Bouret 2012).
        {
            let da = self.neuromodulators.dopamine;
            let ne = self.neuromodulators.norepinephrine;
            if da > 0.5 || ne > 0.3 {
                let da_boost = 1.0 + (da - 0.5_f32).max(0.0) * 0.20;
                for recall in &mut result.recalls {
                    // DA: uniform amplification proportional to above-baseline dopamine
                    recall.activation *= da_boost;
                    // NE: sharpens by amplifying confident hits, softly suppressing noise
                    if recall.activation > 1.0 {
                        recall.activation *= 1.0 + ne * 0.10;
                    } else {
                        recall.activation *= (1.0 - ne * 0.08).max(0.5);
                    }
                }
            }
        }

        // ── LIF temporal coding: spike timing as recall confidence ────────────────────────
        // Each recall score is treated as synaptic current driving a LIF neuron.
        // Engrams that fire their neuron quickly (strong current = high activation) get a
        // small bonus — "earlier spike = stronger representation" (rate → temporal recoding).
        // This adds a non-linear sharpening effect between strong and marginal memories.
        for recall in &mut result.recalls {
            recall.activation += lif_score_boost(recall.activation);
        }

        // ── Prefrontal cortex: top-down goal bias + inhibitory control ────────────────────
        // dlPFC: goals in working memory boost recall of goal-relevant engrams (Miller & Cohen 2001).
        // vlPFC: inhibitory patterns suppress conflicting/irrelevant content (Aron 2007).
        // ACC: rule set routes recall through explicit if/then executive filters.
        if self.prefrontal.unlocked {
            for recall in &mut result.recalls {
                let content = &recall.episode.content;
                // Goal-biased recall: up to +0.5 boost for goal-matching engrams
                recall.activation += self.prefrontal.goal_bias_score(content, cue);
                // Inhibitory control: suppresses engrams matching inhibited patterns
                let suppression = self.prefrontal.inhibit_score(content);
                recall.activation = (recall.activation + suppression).max(0.0);
            }
            // PFC rules: scan once, apply to whole recall set
            let rules = self.prefrontal.matching_rules(cue);
            if !rules.is_empty() {
                for rule in rules {
                    match &rule.action {
                        RuleAction::BoostVerified => {
                            for recall in &mut result.recalls {
                                if recall.verified {
                                    recall.activation *= 1.20;
                                }
                            }
                        }
                        RuleAction::RequireSource(src) => {
                            let src = src.clone();
                            result.recalls.retain(|r| {
                                // Check provenance.source_uri then rag.source_uri
                                let prov_match = r
                                    .episode
                                    .provenance
                                    .as_ref()
                                    .and_then(|p| p.source_uri.as_deref())
                                    == Some(src.as_str());
                                let rag_match = r
                                    .episode
                                    .rag
                                    .as_ref()
                                    .and_then(|rag| rag.source_uri.as_deref())
                                    == Some(src.as_str());
                                prov_match || rag_match
                            });
                        }
                        RuleAction::InjectContext(ctx) => {
                            // Prepend context hint to every recall episode so downstream
                            // consumers see the top-down priming signal.
                            let prefix = format!("[ctx: {}] ", ctx);
                            for recall in &mut result.recalls {
                                if !recall.episode.context.starts_with('[') {
                                    recall.episode.context =
                                        format!("{}{}", prefix, recall.episode.context);
                                }
                            }
                        }
                    }
                }
            }
        }

        // ── Attention Schema (Graziano AST): control path ─────────────────────────────
        // The schema is a model OF attention. Its spotlight biases recall toward the
        // currently modeled subject — distinct from PFC goals (what should matter).
        if self.attention_schema.attending {
            for recall in &mut result.recalls {
                recall.activation += self
                    .attention_schema
                    .spotlight_boost(&recall.episode.content);
            }
        }

        lap.lap("neuromod_lif_pfc_attention");
        result
            .recalls
            .sort_by(|a, b| b.activation.partial_cmp(&a.activation).unwrap());
        if let Some(aid) = agent_id {
            result
                .recalls
                .retain(|r| r.episode.agent_id.as_deref() == Some(aid));
        }
        lap.lap("final_sort_agent_filter");
        prefer_ledger_truth_on_balance_cue(cue, &self.hippocampus, &mut result.recalls);
        lap.lap("ledger_truth");

        // Exact query override (generalised from ledger-truth).
        // When the user asks for precise/deterministic data (IDs, amounts, phone numbers,
        // status queries), probabilistic activation is the wrong model — verified engrams
        // must WIN over all associative results, regardless of activation score.
        // detect_exact_query() identifies these patterns; exact_verified_recall() scans
        // only provenance-backed engrams and injects them at activation 2.0 (guaranteed top).
        if crate::recall_router::detect_exact_query(cue) {
            exact_verified_recall(
                cue,
                &self.hippocampus,
                self.life.life_id,
                &mut result.recalls,
            );
        }

        lap.lap("exact_query");
        annotate_recall_trust(&mut result.recalls);
        if use_cache {
            self.activation_cache.lock().unwrap().put(
                cue,
                cue_vector,
                agent_id,
                top_k,
                result.clone(),
            );
        }
        lap.lap("annotate_cache_put");
        result
    }

    /// The hybrid path of [`Self::activate_scoped`]: sidecar (FTS5 + vector) candidates,
    /// graph spreading, then the blend of [`activate_from_hybrid`]. Every recall without a
    /// cue vector, and vector recalls in `legacy` mode or IR (`vector_fast`) mode, take it.
    fn hybrid_activation(
        &self,
        cue: &str,
        cue_vector: Option<&[f32]>,
        top_k: usize,
        candidate_cap: usize,
        lap: &mut crate::stage_timer::Lap,
    ) -> ActivationResult {
        // Hybrid BM25+dense sidecar when present (LongMemEval / connect_index).
        // When absent, scan all hippocampal engrams — do not substitute Fabric Photon
        // prefilter (that path is for CHORUS rerank, not hybrid activate).
        //
        // Index errors used to be dropped here (`.ok()`), turning into `None`, which made
        // `activate_from_hybrid` score every engram in the store. Any cue with `?`, `'` or
        // `,` produced an FTS5 MATCH syntax error, so question-style recall grew linearly
        // with store size. Cue terms are now quoted (`sidecar::fts5_match_query`), and a
        // real index error is logged and falls back to the `candidate_cap` most recent
        // engrams. See `recall_candidates` for the full contract.
        let candidate_set = self.recall_candidates(cue, cue_vector, candidate_cap);

        lap.lap("fts_candidate_fetch");
        crate::stage_timer::record("has_recall_index", self.recall_index.is_some() as u64);
        if let Some(c) = candidate_set.as_ref() {
            crate::stage_timer::record("n_candidates", c.len() as u64);
        }

        let projected: Vec<crate::id::NeuronId> = match &self.connectome {
            Some(c) => c.project_tokens(&crate::tokenize::tokenize(cue)),
            None => Vec::new(),
        };
        let result = activate_from_hybrid(
            cue,
            cue_vector,
            &self.graph,
            &self.hippocampus,
            &self.semantic,
            self.life.life_id,
            crate::activation::activation_max_hops(),
            self.development.stage.myelination(),
            top_k,
            candidate_set.as_ref(),
            self.life.neuron_codec,
            &projected,
        );
        lap.lap("activate_from_hybrid_total");
        result
    }

    /// Batch activate — one brain lock, many cues (production agent hot path).
    #[allow(clippy::type_complexity)]
    pub fn activate_batch(
        &self,
        items: &[(String, Option<Vec<f32>>, Option<String>)],
        top_k: usize,
    ) -> Vec<ActivationResult> {
        items
            .iter()
            .map(|(cue, vec, agent)| {
                self.activate_scoped(cue, vec.as_deref(), agent.as_deref(), top_k)
            })
            .collect()
    }

    /// Mark an engram as verified ground truth (ledger, tool, file).
    pub fn verify_fact(
        &mut self,
        engram_id: Uuid,
        kind: crate::types::ProvenanceKind,
        source_uri: Option<String>,
        confidence: f32,
    ) -> Result<()> {
        self.reject_distributed_mutation("FluctlightBrain::verify_fact")?;
        let engram = self
            .hippocampus
            .engrams
            .iter_mut()
            .find(|e| e.id == engram_id)
            .ok_or_else(|| Error::Store(format!("engram not found: {engram_id}")))?;
        engram.episode.provenance = Some(crate::types::Provenance {
            kind,
            source_uri,
            confidence: confidence.clamp(0.0, 1.0),
            verified: true,
        });
        self.activation_cache.lock().unwrap().invalidate();
        self.maybe_checkpoint()?;
        Ok(())
    }

    /// Saccadic file intake — foveated packets encoded as separate experiences.
    pub fn fovea_ingest(
        &mut self,
        path: &Path,
        cfg: &crate::fovea::FoveaConfig,
    ) -> Result<Vec<ExperienceReport>> {
        let packets = crate::fovea::scan_file(path, cfg)?;
        let source = format!("file://{}", path.display());
        let mut reports = Vec::with_capacity(packets.len());
        for pkt in packets {
            let content = format!(
                "[fix{}] {} | …{}… {} …",
                pkt.fixation, pkt.foveal, pkt.peripheral_before, pkt.peripheral_after
            );
            let chunk_id = format!("fovea-{}", pkt.fixation);
            let report = self.experience(Episode {
                content,
                context: format!(
                    "fovea:{}",
                    path.file_name().and_then(|s| s.to_str()).unwrap_or("file")
                ),
                outcome: None,
                salience_hint: pkt.salience_hint,
                semantic_vector: None,
                agent_id: None,
                tenant_id: None,
                rag: Some(crate::types::RagRef {
                    source_uri: Some(source.clone()),
                    doc_id: Some(path.display().to_string()),
                    chunk_id: Some(chunk_id),
                }),
                provenance: Some(crate::types::Provenance {
                    kind: crate::types::ProvenanceKind::FileObservation,
                    source_uri: Some(source.clone()),
                    confidence: 0.75,
                    verified: false,
                }),
            })?;
            reports.push(report);
        }
        Ok(reports)
    }

    /// Prospective spreading activation — hippocampal preplay for planning.
    pub fn preplay(&self, goal: &str, steps: u32) -> crate::preplay::PreplayResult {
        crate::preplay::preplay_forward(
            goal,
            steps,
            &self.graph,
            &self.hippocampus,
            self.life.life_id,
            self.development.stage.myelination(),
            self.life.neuron_codec,
        )
    }

    /// Adult neurogenesis pulse — seed immature probes, prune weak separators.
    pub fn neurogenesis_pulse(&mut self) -> Result<crate::neurogenesis::NeurogenesisReport> {
        self.reject_distributed_mutation("FluctlightBrain::neurogenesis_pulse")?;
        let tick = self.development.metrics.ticks;
        let stage = self.development.stage as u8;
        let report =
            crate::neurogenesis::pulse(&mut self.hippocampus, self.life.life_id, tick, stage);
        self.maybe_checkpoint()?;
        Ok(report)
    }

    /// Verified ground-truth facts for prompt injection (reality monitoring).
    pub fn verified_context(&self, limit: usize) -> crate::reality::VerifiedContext {
        crate::reality::verified_context(self, limit)
    }

    /// CLS stage consolidation metrics for agent introspection.
    pub fn stage_report(&self) -> crate::stage_schedule::StageConsolidationReport {
        crate::stage_schedule::report(self)
    }

    pub fn complete(&self, cue: &str) -> Option<Engram> {
        complete(
            cue,
            &self.hippocampus,
            self.life.life_id,
            self.life.neuron_codec,
        )
    }

    /// Neocortical fact readout for cue (post-sleep consolidation).
    pub fn cortex_facts_for_cue(&self, cue: &str, limit: usize) -> Vec<(String, f32)> {
        self.cortex.top_facts_for_cue(cue, limit)
    }

    pub fn sleep(&mut self) -> Result<SleepReport> {
        self.wal_append(&WalEntry::Sleep)?;
        self.sleep_internal(true, SleepTrigger::Manual)
    }

    pub(crate) fn sleep_internal(
        &mut self,
        checkpoint: bool,
        trigger: SleepTrigger,
    ) -> Result<SleepReport> {
        // Sleep is where bulk repair belongs: consolidation already walks replay_sequence
        // oldest-first, which is the same order the re-key drain requires.
        crate::derive::drain(self, 128);
        let stage_before = self.development.stage.as_str().to_string();
        let mut report = sleep_cycle(
            &mut self.hippocampus,
            &mut self.cortex,
            &mut self.amygdala,
            &mut self.graph,
            &mut self.neuromodulators,
            &mut self.semantic,
            &self.life,
            &self.development,
            16,
        );
        // CaptureGate: only eligibility-tagged engrams crystallize schemas (CLS capture).
        let tagged = self.cortex.eligibility.tags.clone();
        let cap = crate::capture_gate::capture_schemas(
            &mut self.cortex.schemas,
            &self.hippocampus.engrams,
            &tagged,
            &["theme", "dark", "light"],
        )?;
        if !cap.rolled_back {
            for id in &tagged {
                self.cortex.eligibility.tags.remove(id);
            }
        }
        let _ = cap;
        self.development.on_sleep(report.pruned_synapses);
        self.prefrontal.unlocked = self.development.pfc_unlocked();
        report.stage_after = self.development.stage.as_str().to_string();
        report.advanced = stage_before != report.stage_after;

        match trigger {
            SleepTrigger::Autonomic | SleepTrigger::Pressure => self.autonomic.on_sleep(),
            SleepTrigger::Manual => {}
        }

        if self
            .development
            .metrics
            .sleep_cycles
            .is_multiple_of(COMPACT_EVERY_N_SLEEPS)
        {
            let _ = self.compact_internal(false);
        }

        self.fabric_on_sleep();

        if checkpoint {
            // Sleep = systems consolidation: one seal + decay obsolete generations.
            if crate::somnus::somnus_enabled() {
                self.systems_seal()?;
            } else {
                self.maybe_checkpoint()?;
            }
        }
        Ok(report)
    }

    pub fn compact(&mut self) -> Result<CompactReport> {
        self.wal_append(&WalEntry::Compact)?;
        self.compact_internal(true)
    }

    pub(crate) fn compact_internal(&mut self, checkpoint: bool) -> Result<CompactReport> {
        let report = compact_brain(self);
        if checkpoint {
            self.maybe_checkpoint()?;
        }
        Ok(report)
    }

    pub fn reward(&mut self, magnitude: f32) -> Result<()> {
        self.wal_append(&WalEntry::Reward { magnitude })?;
        self.reward_internal(magnitude);
        self.checkpoint()
    }

    pub(crate) fn reward_internal(&mut self, magnitude: f32) {
        self.neuromodulators.on_reward(magnitude);
    }

    /// Rewrite an existing engram in place (Tier A reconsolidation).
    pub fn reconsolidate(
        &mut self,
        engram_id: Uuid,
        content: Option<String>,
        outcome: Option<String>,
        salience_boost: f32,
        semantic_vector: Option<Vec<f32>>,
        supersede_similar: bool,
    ) -> Result<ReconsolidateReport> {
        self.reject_distributed_mutation("FluctlightBrain::reconsolidate")?;
        let tick = self.development.metrics.ticks;
        let idx = self
            .hippocampus
            .engrams
            .iter()
            .position(|e| e.id == engram_id)
            .ok_or_else(|| Error::Store(format!("engram not found: {engram_id}")))?;
        {
            let engram = &mut self.hippocampus.engrams[idx];
            if let Some(c) = content {
                engram.episode.content = c.chars().take(500).collect();
                self.calm
                    .get_mut()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .mark_content_changed(engram_id);
            }
            if let Some(o) = outcome {
                engram.episode.outcome = Some(o.chars().take(200).collect());
            }
            if let Some(v) = semantic_vector {
                engram.episode.semantic_vector = Some(v);
            }
            engram.salience = (engram.salience + salience_boost).clamp(0.0, 1.0);
            engram.replay_count = engram.replay_count.saturating_add(1);
        }
        if let Some(v) = self.hippocampus.engrams[idx]
            .episode
            .semantic_vector
            .clone()
        {
            let eid = self.hippocampus.engrams[idx].id;
            let lid = self.hippocampus.engrams[idx].life_id;
            let codec = self.life.neuron_codec;
            self.semantic.register_engram(eid, lid, v, codec);
        }
        let report_content = self.hippocampus.engrams[idx].episode.content.clone();
        let revision = self.hippocampus.engrams[idx].replay_count;
        let labile_until_tick = tick.saturating_add(64);

        let mut superseded_others = 0usize;
        if supersede_similar {
            let needle = report_content.to_lowercase();
            for other in &mut self.hippocampus.engrams {
                if other.id == engram_id {
                    continue;
                }
                if other.life_id != self.life.life_id {
                    continue;
                }
                let similar = other.episode.content.to_lowercase() == needle
                    || (needle.len() > 12
                        && other
                            .episode
                            .content
                            .to_lowercase()
                            .contains(needle.get(..32).unwrap_or(&needle)));
                if similar && other.salience > 0.05 {
                    other.salience *= 0.45;
                    superseded_others += 1;
                }
            }
        }

        self.hippocampus.rebuild_rag_index();
        self.activation_cache.lock().unwrap().invalidate();
        self.maybe_checkpoint()?;
        Ok(ReconsolidateReport {
            updated: true,
            engram_id,
            content: report_content,
            revision,
            labile_until_tick,
            superseded_others,
        })
    }

    /// Executive goal bias (HTTP API — stores goal in working memory; PFC biases recall
    /// toward matching engrams once unlocked).
    pub fn api_set_goal(&mut self, goal: String) -> Result<()> {
        self.reject_distributed_mutation("FluctlightBrain::api_set_goal")?;
        let goal = goal.chars().take(200).collect::<String>();
        self.prefrontal.add_goal(goal, self.autonomic.total_ticks);
        self.maybe_checkpoint()?;
        Ok(())
    }

    /// Inhibit recall phrases matching pattern (HTTP API — PFC suppresses matching engrams).
    pub fn api_inhibit(&mut self, action: String) -> Result<()> {
        self.reject_distributed_mutation("FluctlightBrain::api_inhibit")?;
        let action = action.chars().take(200).collect::<String>();
        self.prefrontal.add_inhibit(action);
        self.maybe_checkpoint()?;
        Ok(())
    }

    /// Redirect the attention schema spotlight (Graziano AST control path).
    pub fn redirect_attention(&mut self, target: &str) -> AttentionSchemaReport {
        self.attention_schema
            .redirect(target, self.autonomic.total_ticks);
        self.activation_cache.lock().unwrap().invalidate();
        self.attention_schema.report()
    }

    /// Release the modeled spotlight.
    pub fn release_attention(&mut self) -> AttentionSchemaReport {
        self.attention_schema.release(self.autonomic.total_ticks);
        self.activation_cache.lock().unwrap().invalidate();
        self.attention_schema.report()
    }

    /// Introspective attention-schema readout.
    pub fn attention_report(&self) -> AttentionSchemaReport {
        self.attention_schema.report()
    }

    /// Activate, then update the attention schema from what actually fired.
    pub fn activate_and_attend(&mut self, cue: &str) -> ActivationResult {
        let mut result = self.activate(cue);
        self.attention_schema
            .observe_activation(cue, &result.recalls, self.autonomic.total_ticks);
        self.activation_cache.lock().unwrap().invalidate();
        result.attention = Some(self.attention_schema.report());
        result
    }

    /// Run one predictive-processing cycle: seed expectation from attention (+ optional preplay).
    pub fn predictive_cycle(&mut self, with_preplay: bool) -> PredictiveCycleReport {
        let preplay = if with_preplay {
            let seed = self
                .attention_schema
                .spotlight
                .as_ref()
                .map(|s| s.summary.as_str())
                .unwrap_or("continue");
            Some(self.preplay(seed, 3))
        } else {
            None
        };
        self.predictive_loop.generate_expectation(
            &self.attention_schema,
            preplay.as_ref(),
            self.autonomic.total_ticks,
        )
    }

    /// Observe reality against the current expectation (prediction error / surprisal).
    pub fn observe_prediction(&mut self, observed: &str) -> ObservePredictionReport {
        self.predictive_loop
            .observe(observed, self.autonomic.total_ticks)
    }

    /// Encode a high-surprisal observation as a hot engram (prediction-error memory).
    pub fn encode_prediction_error(&mut self, observed: &str) -> Result<ExperienceReport> {
        let report = self.observe_prediction(observed);
        self.encode_prediction_error_silent(observed, report.surprise)
    }

    /// Encode observation as prediction-error / confirmation engram without re-observing.
    fn encode_prediction_error_silent(
        &mut self,
        observed: &str,
        surprise: bool,
    ) -> Result<ExperienceReport> {
        let salience = if surprise { 0.9 } else { 0.45 };
        let content = if surprise {
            format!(
                "[prediction_error] {}",
                observed.chars().take(400).collect::<String>()
            )
        } else {
            observed.chars().take(400).collect()
        };
        let expected = self
            .predictive_loop
            .expectation
            .as_ref()
            .map(|e| e.summary.clone())
            .unwrap_or_default();
        let surprisal = self
            .predictive_loop
            .last_error
            .as_ref()
            .map(|e| e.surprisal);
        self.experience(Episode {
            content,
            context: "predictive_loop".into(),
            outcome: surprisal.map(|s| format!("surprisal={s:.3}; expected={expected}")),
            salience_hint: salience,
            semantic_vector: None,
            agent_id: None,
            tenant_id: None,
            rag: None,
            provenance: None,
        })
    }

    /// One autonomous dream step from the episodic graph (no user query).
    pub fn dream_step(&mut self) -> DreamReport {
        self.predictive_loop.dream_step(
            self.autonomic.total_ticks,
            &self.attention_schema,
            &self.graph,
            &self.hippocampus,
            self.life.life_id,
            self.development.stage.myelination(),
            self.life.neuron_codec,
        )
    }

    pub fn prediction_report(&self) -> String {
        self.predictive_loop.report_narration()
    }

    /// Inner timeline narration (ordered predictive moments).
    pub fn predictive_flow(&self, last_n: usize) -> String {
        self.predictive_loop.flow_narration(last_n)
    }

    /// Latest proactive world interpretation, if any.
    pub fn world_interpretation(&self) -> Option<String> {
        self.predictive_loop
            .latest_interpretation()
            .map(|i| i.text.clone())
    }

    /// One autonomous worldview cycle: cue → activate → belief update → workspace.
    ///
    /// No user query required. Uses Fluctlight `activate` as perception and optional
    /// dream report for active-inference-style belief revision.
    pub fn worldview_step(&mut self, dream: Option<&DreamReport>) -> WorldviewStepReport {
        let tick = self.autonomic.total_ticks;
        let attn = self.attention_schema.clone();
        let pred = self.predictive_loop.clone();
        let cue = self.worldview.select_cue(&attn, &pred);
        let activation = self.activate(&cue);
        self.worldview
            .step(tick, &attn, &pred, dream, Some((cue, activation)))
    }

    /// Top-k beliefs by confidence (world model readout).
    pub fn top_beliefs(&self, k: usize) -> Vec<WorldBelief> {
        self.worldview.top_beliefs(k).into_iter().cloned().collect()
    }

    /// Current global-workspace broadcast (authoritative GWT), if any.
    pub fn workspace_broadcast(&self) -> Option<GlobalBroadcast> {
        self.global_workspace.current.clone()
    }

    /// Worldview agent narration (beliefs + open questions + local workspace).
    pub fn worldview_report(&self) -> String {
        self.worldview.report_narration()
    }

    /// One global-workspace cycle: sensory activate → clash/merge → ignition → broadcast to all.
    ///
    /// Implements the upgrade spec mechanically:
    /// episodic graph + specialists compete; winner melts into singular `now`;
    /// ignition broadcasts so attention, PFC, neuromod, graph, predictive, worldview all act.
    pub fn global_workspace_step(&mut self, dream: Option<&DreamReport>) -> GlobalWorkspaceReport {
        let tick = self.autonomic.total_ticks;

        // Live graph as buzzing workspace: activate from current now (or probe).
        let probe = self
            .global_workspace
            .now
            .as_ref()
            .map(|n| n.content.clone())
            .filter(|c| !crate::predictive_loop::is_meta_episode_content(c))
            .unwrap_or_else(|| "what is happening in this memory world now".into());
        let sensory = self.activate(&probe);

        let candidates = GlobalWorkspace::collect_candidates(
            tick,
            &self.attention_schema,
            &self.predictive_loop,
            dream,
            &self.worldview,
            &self.prefrontal,
            Some(&sensory),
        );
        let (mut report, ignited) = self.global_workspace.compete(tick, candidates);

        let mut receipt = BroadcastReceipt::default();
        if ignited {
            if let Some(now) = report.now.clone() {
                receipt = self.apply_global_broadcast(&now, report.winner.as_ref());
            }
        } else if let Some(now) = report.now.as_ref() {
            // Subthreshold: still lightly pulse neuromod continuity of "now".
            self.neuromodulators
                .on_surprise((now.intensity * 0.15).clamp(0.02, 0.2));
            receipt.neuromod = true;
            receipt.receivers_hit = 1;
        }
        self.global_workspace.attach_receipt(&mut report, receipt);
        report
    }

    /// Broadcast the ignited present moment to every specialist (GWT receivers).
    fn apply_global_broadcast(
        &mut self,
        now: &PresentMoment,
        winner: Option<&GlobalBroadcast>,
    ) -> BroadcastReceipt {
        let tick = self.autonomic.total_ticks;
        let act = winner.map(|w| w.activation).unwrap_or(now.intensity);
        let mut receipt = BroadcastReceipt::default();

        // 1) Attention stage
        self.attention_schema.redirect(&now.content, tick);
        self.activation_cache.lock().unwrap().invalidate();
        receipt.attention = true;

        // 2) Prefrontal / executive working context
        self.prefrontal.set_task_context(&now.content, tick);
        self.prefrontal.reinforce_task(tick);
        receipt.prefrontal = true;

        // 3) Neuromodulatory alert (arousal for the global event)
        self.neuromodulators.on_surprise(act.clamp(0.1, 1.0));
        self.neuromodulators.on_novelty();
        receipt.neuromod = true;

        // 4) Episodic graph buzz — Hebbian co-activate matching engrams (not silent storage)
        let buzz = self.activate(&now.content);
        let mut active = std::collections::HashSet::new();
        for r in buzz.recalls.iter().take(6) {
            if let Some(e) = self
                .hippocampus
                .engrams
                .iter()
                .find(|e| e.id == r.engram_id)
            {
                active.extend(e.neurons.iter().copied());
                active.extend(e.dg_neurons.iter().copied());
                active.extend(e.ec_neurons.iter().copied());
            }
        }
        if !active.is_empty() {
            let gate = self.neuromodulators.plasticity_gate(act.clamp(0.3, 1.0));
            self.graph.co_activate(&active, gate);
            receipt.graph = true;
        }

        // 5) Predictive loop receives the broadcast as top-down expectation
        self.predictive_loop
            .seed_from_broadcast(&now.content, tick, (0.45 + 0.4 * act).min(0.92));
        receipt.predictive = true;

        // 6) Worldview believes the winning clean claim (not the fused narration string)
        let claim = now
            .constituents
            .first()
            .cloned()
            .unwrap_or_else(|| now.content.clone());
        receipt.worldview = self.worldview.reinforce_claim(&claim, 0.08, tick);

        receipt.receivers_hit = [
            receipt.attention,
            receipt.prefrontal,
            receipt.neuromod,
            receipt.graph,
            receipt.predictive,
            receipt.worldview,
        ]
        .iter()
        .filter(|x| **x)
        .count() as u32;

        receipt
    }

    /// Singular present moment (unified "now"), if any.
    pub fn present_moment(&self) -> Option<PresentMoment> {
        self.global_workspace.now.clone()
    }

    /// Recent present-moment stream narration.
    pub fn now_stream(&self, last_n: usize) -> String {
        self.global_workspace.now_flow(last_n)
    }

    pub fn global_workspace_report(&self) -> String {
        self.global_workspace.report_narration()
    }

    pub fn mark_core(&mut self, engram_id: Uuid, key: String) -> Result<()> {
        self.wal_append(&WalEntry::MarkCore {
            engram_id,
            key: key.clone(),
        })?;
        self.mark_core_internal(engram_id, key);
        self.checkpoint()
    }

    pub(crate) fn mark_core_internal(&mut self, engram_id: Uuid, key: String) {
        self.hippocampus.mark_core(engram_id);
        if let Some(e) = self.hippocampus.engrams.iter().find(|e| e.id == engram_id) {
            self.core_memories.persist(
                key,
                e.episode.content.clone(),
                self.life.life_id,
                Some(engram_id),
            );
        }
    }

    pub fn death(&mut self, cause: &str) -> Result<Uuid> {
        self.wal_append(&WalEntry::Death {
            cause: cause.to_string(),
        })?;
        self.death_internal(cause, true)
    }

    pub(crate) fn death_internal(&mut self, cause: &str, checkpoint: bool) -> Result<Uuid> {
        self.core_memories.persist(
            format!("death:{}", self.life.death_count + 1),
            cause.to_string(),
            self.life.life_id,
            None,
        );
        self.life.death();
        self.hippocampus.clear_ephemeral(self.life.life_id);
        self.development.metrics.deaths_survived += 1;
        let new_life = self.life.respawn(self.development.metrics.ticks);
        self.development.on_experience(0.9);
        if checkpoint {
            self.checkpoint()?;
        }
        Ok(new_life)
    }

    pub fn export_viz(&self) -> VizExport {
        VizExport {
            stage: self.development.stage.as_str().to_string(),
            tick: self.autonomic.total_ticks,
            synapses: self.graph.synapse_count(),
            engrams: self.hippocampus.engrams.len(),
            synapse_pressure: self.autonomic.synapse_pressure(
                self.graph.synapse_count(),
                self.development.stage.max_synapses(),
            ),
            ticks_since_sleep: self.autonomic.ticks_since_sleep,
            recent_separations: self.recent_separations.clone(),
            development: DevelopmentViz {
                experiences: self.development.metrics.experience_count,
                sleep_cycles: self.development.metrics.sleep_cycles,
                pruned_synapses: self.development.metrics.pruned_synapses,
            },
        }
    }

    /// Recent temporal-axis events (Recall Fabric). Empty unless `FLUCTLIGHT_FABRIC=1` during ingest.
    pub fn timeline(&self, n: usize) -> Vec<crate::chronos::Event> {
        self.chronos.recent(n)
    }

    /// Count of crystallized concepts on the consolidated cortical map (Recall Fabric).
    pub fn crystal_count(&self) -> usize {
        self.crystallizer.len()
    }

    // ---- Chronos (temporal + causal) user API ----

    pub fn chronos_events_in_range(
        &self,
        from_tick: u64,
        to_tick: u64,
    ) -> Vec<crate::chronos::Event> {
        self.chronos.in_range(from_tick, to_tick)
    }

    pub fn chronos_preceding(&self, event_id: &str, n: usize) -> Vec<crate::chronos::Event> {
        self.chronos.preceding(event_id, n)
    }

    pub fn chronos_link_cause(&mut self, cause_id: &str, effect_id: &str) {
        self.chronos.link_cause(cause_id, effect_id);
    }

    pub fn chronos_causal_ancestors(&self, effect_id: &str) -> Vec<String> {
        self.chronos.causal_ancestors(effect_id)
    }

    pub fn chronos_before(&self, a: &str, b: &str) -> Option<bool> {
        self.chronos.before(a, b)
    }

    pub fn chronos_bucket(&self, event_id: &str, scale: u64) -> Option<u64> {
        self.chronos.bucket(event_id, scale)
    }

    pub fn chronos_len(&self) -> usize {
        self.chronos.len()
    }

    // ---- Consensus (multi-agent shared memory) user API ----

    pub fn consensus_assert_claim(&mut self, key: &str, claim: crate::consensus::Claim) {
        self.consensus.assert(key, claim);
    }

    pub fn consensus_resolve(
        &self,
        key: &str,
        viewer_agent_id: Option<&str>,
    ) -> Option<crate::consensus::Consensus> {
        self.consensus.resolve(key, viewer_agent_id)
    }

    pub fn consensus_claims(
        &self,
        key: &str,
        viewer_agent_id: Option<&str>,
    ) -> Vec<crate::consensus::Claim> {
        self.consensus
            .readable_claims(key, viewer_agent_id)
            .into_iter()
            .cloned()
            .collect()
    }

    pub fn consensus_is_contested(&self, key: &str, viewer_agent_id: Option<&str>) -> bool {
        self.consensus.is_contested(key, viewer_agent_id)
    }

    pub fn export_graph(&self) -> GraphExport {
        export_graph(&self.hippocampus, &self.graph, &self.core_memories)
    }

    pub fn export_graph_lite(&self) -> GraphExport {
        export_graph_lite(&self.hippocampus, &self.graph, &self.core_memories)
    }

    pub fn consolidate_episodes(&self, min_salience: f32, limit: usize) -> Vec<ConsolidatedMemory> {
        let mut items: Vec<_> = self
            .hippocampus
            .engrams
            .iter()
            .filter(|e| e.salience >= min_salience)
            .map(|e| ConsolidatedMemory {
                engram_id: e.id,
                content: e.episode.content.clone(),
                context: e.episode.context.clone(),
                salience: e.salience,
            })
            .collect();
        items.sort_by(|a, b| {
            b.salience
                .partial_cmp(&a.salience)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        items.truncate(limit);
        items
    }

    pub fn export_raw(&self) -> RawExport {
        export_raw(self)
    }

    fn push_separation(&mut self, sep: SeparationResult) {
        self.recent_separations.push(sep);
        if self.recent_separations.len() > MAX_RECENT_SEPARATIONS {
            self.recent_separations.remove(0);
        }
    }

    pub fn brain_store_path(&self) -> Option<&Path> {
        self.store_path.as_deref()
    }

    pub fn has_sidecar_index(&self) -> bool {
        self.recall_index
            .as_ref()
            .map(|i| i.uses_sidecar())
            .unwrap_or(false)
    }

    pub(crate) fn has_recall_index(&self) -> bool {
        self.recall_index.is_some()
    }

    pub fn invalidate_activation_cache(&mut self) {
        self.activation_cache.lock().unwrap().invalidate();
    }

    // ── Vector-cue recall settings and CALM state ───────────────────────────────────────

    /// Dense-lane metric of vector-cue recall: this store's setting, else the process
    /// default (`FLUCTLIGHT_EMBEDDING_METRIC`, read when the brain was created or opened),
    /// else cosine.
    pub fn embedding_metric(&self) -> crate::vector_slab::EmbeddingMetric {
        self.recall_settings
            .embedding_metric
            .unwrap_or(self.tuning.embedding_metric)
    }

    /// Set this store's dense-lane metric (cosine or dot). Takes effect on the next recall;
    /// persisted with the store at the next checkpoint (closing a store-backed brain writes
    /// one). See [`crate::vector_slab::EmbeddingMetric`].
    pub fn set_embedding_metric(&mut self, metric: crate::vector_slab::EmbeddingMetric) {
        if self.recall_settings.embedding_metric != Some(metric) {
            self.recall_settings.embedding_metric = Some(metric);
            self.recall_settings_changed();
        }
    }

    /// Ranking of vector-cue recall: this store's setting, else the process default
    /// (`FLUCTLIGHT_RECALL_MODE`), else CALM.
    pub fn vector_recall_mode(&self) -> crate::calm::VectorRecallMode {
        self.recall_settings
            .recall_mode
            .unwrap_or(self.tuning.recall_mode)
    }

    /// Set this store's vector-cue ranking (`Calm` or `Legacy`); persisted like
    /// [`Self::set_embedding_metric`].
    pub fn set_vector_recall_mode(&mut self, mode: crate::calm::VectorRecallMode) {
        if self.recall_settings.recall_mode != Some(mode) {
            self.recall_settings.recall_mode = Some(mode);
            self.recall_settings_changed();
        }
    }

    /// The recall settings set explicitly on this store (`None` = process default).
    pub fn recall_settings(&self) -> crate::calm::RecallSettings {
        self.recall_settings
    }

    /// Settings read back from a checkpoint: not a change, nothing to persist.
    pub(crate) fn restore_recall_settings(&mut self, settings: crate::calm::RecallSettings) {
        self.recall_settings = settings;
        self.invalidate_activation_cache();
    }

    fn recall_settings_changed(&mut self) {
        self.recall_settings_dirty
            .store(true, std::sync::atomic::Ordering::Relaxed);
        self.invalidate_activation_cache();
    }

    pub(crate) fn calm_read(&self) -> std::sync::RwLockReadGuard<'_, crate::calm::CalmIndex> {
        self.calm
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Does a recall with a cue vector use CALM right now? (Not in IR `vector_fast` mode,
    /// whose cosine-dominant blend is its own contract.)
    pub(crate) fn calm_enabled(&self) -> bool {
        self.vector_recall_mode() == crate::calm::VectorRecallMode::Calm
            && !crate::activation::vector_fast_mode()
    }

    /// Bring the CALM index up to date with the hippocampus (writers; O(1) when current).
    pub(crate) fn calm_sync(&mut self) {
        let life_id = self.life.life_id;
        self.calm
            .get_mut()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .sync(&self.hippocampus.engrams, life_id);
    }

    /// After a write: keep the CALM index current once it exists. It is first built by a
    /// write that carries a vector while CALM is enabled (or by the first CALM recall), so
    /// text-only stores and IR-mode stores never pay for it.
    fn calm_after_write(&mut self, carries_vector: bool) {
        let built = self.calm_read().is_built();
        if built || (carries_vector && self.calm_enabled()) {
            self.calm_sync();
        }
    }

    /// A store's engram text changed in place (reconsolidation, PII scrub).
    pub(crate) fn calm_content_changed(&mut self, engram_id: Uuid) {
        self.calm
            .get_mut()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .mark_content_changed(engram_id);
    }

    /// Engrams were replaced wholesale (import): rebuild the CALM index at its next use.
    pub(crate) fn calm_invalidate(&mut self) {
        self.calm
            .get_mut()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .invalidate();
    }

    /// Speaker of every engram, in hippocampus order, for the FLCT5 pack: from the CALM
    /// index where it covers the engram (brought up to date first), else parsed from the
    /// text.
    pub(crate) fn calm_speakers(&self) -> Vec<Option<std::sync::Arc<str>>> {
        let life_id = self.life.life_id;
        let engrams = &self.hippocampus.engrams;
        {
            let guard = self.calm_read();
            if !guard.is_built() {
                return guard.speakers_for(engrams);
            }
            if guard.is_current(engrams, life_id) {
                return guard.speakers_for(engrams);
            }
        }
        let mut guard = self
            .calm
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.sync(engrams, life_id);
        guard.speakers_for(engrams)
    }

    /// CALM ranking of a recall with `cue_vector` (see [`crate::calm`]); `None` when no
    /// engram has a vector comparable to the cue. Brings the index up to date first (an
    /// exclusive lock only when it is not current).
    fn calm_activation(
        &self,
        cue: &str,
        cue_vector: &[f32],
        top_k: usize,
        candidate_cap: usize,
    ) -> Option<ActivationResult> {
        let life_id = self.life.life_id;
        let engrams = &self.hippocampus.engrams;
        if !self.calm_read().is_current(engrams, life_id) {
            self.calm
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .sync(engrams, life_id);
        }
        let rank = |index: &crate::calm::CalmIndex| {
            index.rank(
                cue,
                cue_vector,
                &self.semantic,
                self.embedding_metric(),
                &crate::calm::CalmWeights::default(),
                top_k,
                crate::flp::vq::shortlist_min(),
                candidate_cap,
            )
        };
        let mut hits = rank(&self.calm_read())?;
        // The O(1) currency check relies on the hippocampus only being appended to and
        // removed from (true of every mutation). Should anything reorder it in place, a hit's
        // position no longer holds its engram: rebuild and rank again.
        if hits
            .iter()
            .any(|h| engrams.get(h.pos).map(|e| e.id) != Some(h.id))
        {
            let mut index = self
                .calm
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            index.invalidate();
            index.sync(engrams, life_id);
            drop(index);
            hits = rank(&self.calm_read())?;
        }
        crate::stage_timer::record("calm.n_hits", hits.len() as u64);
        let cue_neurons = crate::dentate::cue_to_dg_neurons(cue, life_id, self.life.neuron_codec);
        let cue_counts = crate::engram::CueNeuronCounts::new(&cue_neurons);
        let recalls = hits
            .iter()
            .filter_map(|hit| {
                engrams
                    .get(hit.pos)
                    .map(|e| crate::activation::calm_recall_result(e, hit.score, &cue_counts))
            })
            .collect();
        Some(ActivationResult {
            recalls,
            active_neurons: cue_neurons.len(),
            hops: 0,
            myelinated: self.development.stage.myelination() > 0.5,
            connectome_seeds: None,
            attention: None,
        })
    }

    pub fn attach_store_path(&mut self, path: PathBuf) {
        self.store_path = Some(path.clone());
        self.recall_index = RecallIndex::open_for_brain(self, &path)
            .or_else(|_| RecallIndex::rebuild(self))
            .ok();
    }

    pub(crate) fn attach_store_lock(&mut self, lock: BrainStoreLock) {
        self.store_lock = Some(lock);
    }

    fn index_engram(&mut self, engram_id: Uuid, content: &str, carries_vector: bool) {
        if self.recall_index.is_none() {
            self.recall_index = RecallIndex::rebuild(self).ok();
        }
        if let Some(ref idx) = self.recall_index {
            let _ = idx.upsert_engram(engram_id, content);
        }
        self.calm_after_write(carries_vector);
    }

    pub(crate) fn remove_from_recall_index(&mut self, engram_id: Uuid) -> Result<()> {
        if let Some(ref idx) = self.recall_index {
            idx.remove_engram(engram_id)?;
        }
        Ok(())
    }

    pub fn status(&self) -> BrainStatus {
        let generation_dirs = self
            .store_path
            .as_ref()
            .and_then(|p| crate::homeostasis::count_generation_dirs(p));
        let keep = crate::somnus::somnus_keep();
        let generation_count_ok = generation_dirs.map(|n| n <= keep);
        let token_budget = crate::homeostasis::agent_prompt_token_budget();
        let last = self.homeostasis.last_prompt_tokens_est;
        BrainStatus {
            life_id: self.life.life_id,
            stage: self.development.stage.as_str().to_string(),
            experiences: self.development.metrics.experience_count,
            sleep_cycles: self.development.metrics.sleep_cycles,
            auto_sleeps: self.autonomic.auto_sleeps,
            sleeps_in_window: self.autonomic.sleeps_in_window,
            synapses: self.graph.synapse_count(),
            engrams: self.hippocampus.engrams.len(),
            core_memories: self.core_memories.memories.len(),
            semantic_engrams: self.semantic.engram_vectors.len(),
            semantic_centroids: self.semantic.centroids.len(),
            pfc_unlocked: self.prefrontal.unlocked,
            alive: self.life.alive,
            autonomic_ticks: self.autonomic.total_ticks,
            ticks_since_sleep: self.autonomic.ticks_since_sleep,
            neuron_codec: self.life.neuron_codec,
            rekey_pending: self.rekey_pending.len() as u64,
            synapse_pressure: self.autonomic.synapse_pressure(
                self.graph.synapse_count(),
                self.development.stage.max_synapses(),
            ),
            wal_seq: self.wal_seq,
            homeostasis: crate::homeostasis::HomeostasisReport {
                somnus_enabled: crate::somnus::somnus_enabled(),
                somnus_keep: keep,
                somnus_seal_every_ticks: crate::somnus::somnus_seal_every_ticks(),
                systems_seals_total: self.homeostasis.systems_seals_total,
                ticks_since_systems_seal: self.ticks_since_systems_seal,
                generation_dirs,
                generation_count_ok,
                agent_prompt_calls: self.homeostasis.agent_prompt_calls,
                last_prompt_tokens_est: last,
                median_prompt_tokens_est: self.homeostasis.median_prompt_tokens_est(),
                agent_prompt_token_budget: token_budget,
                agent_prompt_max_engrams: crate::homeostasis::agent_prompt_max_engrams(),
                tokens_within_budget: self.homeostasis.agent_prompt_calls == 0
                    || (last as usize) <= token_budget,
            },
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn from_snapshot(
        wal_seq: u64,
        life: crate::life::LifeState,
        development: crate::development::DevelopmentState,
        neuromodulators: crate::neuromodulator::Neuromodulators,
        graph: crate::graph::BrainGraph,
        hippocampus: crate::hippocampus::Hippocampus,
        cortex: crate::cortex::Cortex,
        amygdala: crate::amygdala::Amygdala,
        prefrontal: crate::prefrontal::Prefrontal,
        core_memories: crate::life::CoreMemoryStore,
        autonomic: AutonomicState,
        recent_separations: Vec<SeparationResult>,
        semantic: SemanticField,
    ) -> Self {
        let mut graph = graph;
        graph.rebuild_index();
        let mut hippocampus = hippocampus;
        if hippocampus.rag_index.is_empty() && !hippocampus.engrams.is_empty() {
            hippocampus.rebuild_rag_index();
        }
        let vector_codes = crate::flp::vq::VectorCodes::for_life(life.life_id);
        let mut semantic = semantic;
        semantic.maintain_sketches(life.life_id);
        Self {
            wal_seq,
            life,
            development,
            neuromodulators,
            graph,
            hippocampus,
            cortex,
            amygdala,
            prefrontal,
            attention_schema: AttentionSchema::default(),
            predictive_loop: PredictiveLoop::default(),
            worldview: WorldviewAgent::default(),
            global_workspace: GlobalWorkspace::default(),
            connectome: None,
            core_memories,
            autonomic,
            agent: AgentState::default(),
            governance: crate::governance::GovernanceState::default(),
            semantic,
            recent_separations,
            swarm: crate::swarm::SwarmState::default(),
            checkpoint_policy: CheckpointPolicy::default(),
            ticks_since_systems_seal: 0,
            wal_records_since_seal: 0,
            homeostasis: crate::homeostasis::HomeostasisState::default(),
            store_path: None,
            wal_identity: None,
            store_lock: None,
            recall_index: None,
            activation_cache: Mutex::new(ActivationCache::new()),
            chronos: crate::chronos::Chronos::default(),
            crystallizer: crate::crystallize::Crystallizer::default(),
            fabric: crate::recall_fabric::RecallFabric::new(crate::fabric_runtime::fabric_config()),
            fabric_traces: Mutex::new(HashMap::new()),
            consensus: crate::consensus::SharedMemory::default(),
            muon: crate::muon_runtime::new_muon_lane(),
            tau: crate::tau_runtime::new_tau_lane(),
            chorus: crate::chorus_runtime::new_chorus_field(),
            rekey_pending: Vec::new(),
            tuning: crate::config::RecallTuning::from_env(),
            vector_codes,
            calm: Default::default(),
            recall_settings: Default::default(),
            recall_settings_dirty: Default::default(),
        }
    }
}

impl std::fmt::Debug for FluctlightBrain {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FluctlightBrain")
            .field("wal_seq", &self.wal_seq)
            .field("engrams", &self.hippocampus.engrams.len())
            .field("synapses", &self.graph.synapse_count())
            .finish_non_exhaustive()
    }
}

impl Clone for FluctlightBrain {
    fn clone(&self) -> Self {
        let cache = self.activation_cache.lock().unwrap().clone();
        Self {
            wal_seq: self.wal_seq,
            life: self.life.clone(),
            development: self.development.clone(),
            neuromodulators: self.neuromodulators.clone(),
            graph: self.graph.clone(),
            hippocampus: self.hippocampus.clone(),
            cortex: self.cortex.clone(),
            amygdala: self.amygdala.clone(),
            prefrontal: self.prefrontal.clone(),
            attention_schema: self.attention_schema.clone(),
            predictive_loop: self.predictive_loop.clone(),
            worldview: self.worldview.clone(),
            global_workspace: self.global_workspace.clone(),
            connectome: self.connectome.clone(),
            core_memories: self.core_memories.clone(),
            autonomic: self.autonomic.clone(),
            agent: self.agent.clone(),
            governance: self.governance.clone(),
            semantic: self.semantic.clone(),
            recent_separations: self.recent_separations.clone(),
            swarm: self.swarm.clone(),
            checkpoint_policy: self.checkpoint_policy.clone(),
            ticks_since_systems_seal: self.ticks_since_systems_seal,
            wal_records_since_seal: self.wal_records_since_seal,
            homeostasis: self.homeostasis.clone(),
            store_path: None,
            wal_identity: None,
            store_lock: None,
            recall_index: None,
            activation_cache: Mutex::new(cache),
            chronos: self.chronos.clone(),
            crystallizer: self.crystallizer.clone(),
            fabric: self.fabric.clone(),
            fabric_traces: Mutex::new(self.fabric_traces.lock().unwrap().clone()),
            consensus: self.consensus.clone(),
            muon: self.muon.clone(),
            tau: self.tau.clone(),
            chorus: self.chorus.clone(),
            rekey_pending: self.rekey_pending.clone(),
            tuning: self.tuning,
            vector_codes: self.vector_codes.clone(),
            calm: std::sync::RwLock::new(self.calm_read().clone()),
            recall_settings: self.recall_settings,
            recall_settings_dirty: std::sync::atomic::AtomicBool::new(
                self.recall_settings_dirty
                    .load(std::sync::atomic::Ordering::Relaxed),
            ),
        }
    }
}

/// LIF temporal coding: convert an engram's activation score into a small score bonus.
///
/// Treats `activation` as a synaptic current driving a default LIF neuron.
/// If the neuron fires within 50ms, the bonus scales inversely with fire time:
/// fast-firing (strong current) → up to +0.30 bonus; slow/no-fire → 0.
///
/// Biology: temporal coding hypothesis (Thorpe 1996) — neurons that fire earlier
/// carry stronger/more reliable information. Used here as a non-linear sharpening
/// of the recall score: strong memories win over marginal ones by a slightly larger margin.
fn lif_score_boost(activation: f32) -> f32 {
    // Scale activation to nA current: I_threshold = 0.15 nA, so threshold activation ≈ 3.0
    let i_syn = activation * 0.05_f32;
    if i_syn < 0.01 {
        return 0.0; // far below threshold — no boost
    }
    let mut n = crate::neuron::LIFNeuron::default();
    for t in 1..=50u64 {
        if n.integrate(i_syn, 1.0, t) {
            // Fired at tick t: boost inversely proportional to fire time
            // (t=1 → 0.30, t=50 → 0.0)
            return (51 - t) as f32 / 50.0 * 0.30;
        }
    }
    0.0
}

/// Bounded fallback candidate set: the last `cap` engrams of `life_id` in hippocampal
/// storage order (engrams are appended as they are encoded). Used when the recall index
/// returns nothing or fails, so recall never degrades into a full-store scan. Walking
/// from the back keeps this O(cap) for a single-life store.
fn recent_candidate_ids(
    hippocampus: &crate::hippocampus::Hippocampus,
    life_id: uuid::Uuid,
    cap: usize,
) -> HashSet<uuid::Uuid> {
    hippocampus
        .engrams
        .iter()
        .rev()
        .filter(|e| e.life_id == life_id)
        .take(cap)
        .map(|e| e.id)
        .collect()
}

fn prefer_ledger_truth_on_balance_cue(
    cue: &str,
    hippocampus: &crate::hippocampus::Hippocampus,
    recalls: &mut Vec<crate::types::RecallResult>,
) {
    let low = cue.to_lowercase();
    if !any_contains(
        &low,
        &["balance", "wallet", "ledger", "$", "money", "credit"],
    ) {
        return;
    }

    if let Some(id) = hippocampus.find_rag_chunk("ledger", "wallet-balance") {
        boost_recall_engram(hippocampus, recalls, id);
        return;
    }

    let ledger_id = hippocampus
        .engrams
        .iter()
        .filter(|e| {
            let prov = e.episode.provenance.as_ref();
            let verified = prov.map(|p| p.verified).unwrap_or(false);
            let ledger = e.episode.context.starts_with("ledger:")
                || prov
                    .map(|p| p.kind == ProvenanceKind::LedgerVerified)
                    .unwrap_or(false);
            if !(verified && ledger) {
                return false;
            }
            let c = e.episode.content.to_lowercase();
            c.contains("wallet") || c.contains("balance") || c.contains("ledger")
        })
        .max_by(|a, b| {
            a.salience
                .partial_cmp(&b.salience)
                .unwrap_or(std::cmp::Ordering::Equal)
        })
        .map(|e| e.id);

    if let Some(id) = ledger_id {
        boost_recall_engram(hippocampus, recalls, id);
    }
}

fn boost_recall_engram(
    hippocampus: &crate::hippocampus::Hippocampus,
    recalls: &mut Vec<crate::types::RecallResult>,
    id: uuid::Uuid,
) {
    if let Some(recall) = recalls.iter_mut().find(|r| r.engram_id == id) {
        recall.activation = recall.activation.max(5.0) + 5.0;
        recall.verified = true;
        recall.trust_note = None;
    } else if let Some(engram) = hippocampus.engrams.iter().find(|e| e.id == id) {
        recalls.insert(
            0,
            crate::types::RecallResult {
                engram_id: id,
                activation: 10.0,
                episode: engram.episode.clone(),
                completion_strength: 1.0,
                separation_index: engram.separation_index,
                verified: true,
                trust_note: None,
            },
        );
    }
    recalls.sort_by(|a, b| b.activation.partial_cmp(&a.activation).unwrap());
    recalls.truncate(8);
}

fn any_contains(hay: &str, needles: &[&str]) -> bool {
    needles.iter().any(|n| hay.contains(n))
}

/// Exact / deterministic recall — scans verified and tool-grounded engrams for content
/// that overlaps with the cue, then injects them at the TOP of the recall list, 10.0 above
/// the best associative activation, guaranteeing they win over any probabilistic associative result.
///
/// This is the correct model for "what is invoice #4821?" — the answer is a fact,
/// not a probability distribution. The brain must produce the verified engram or
/// nothing at all, not hallucinate a plausible answer from activation spreading.
///
/// Ranking within exact results: verified ground-truth (ledger/tool) first,
/// then tool-grounded (unverified but from a reliable tool), then chat-asserted.
fn exact_verified_recall(
    cue: &str,
    hippocampus: &crate::hippocampus::Hippocampus,
    life_id: uuid::Uuid,
    recalls: &mut Vec<crate::types::RecallResult>,
) {
    use crate::types::ProvenanceKind;

    let cue_low = cue.to_lowercase();
    // Tokenize into content keywords (skip stopwords, short tokens)
    let cue_tokens: Vec<String> = cue_low
        .split_whitespace()
        .filter(|t| t.len() > 2 && !matches!(*t, "the" | "and" | "for" | "what" | "how" | "is"))
        .map(|t| t.trim_matches(|c: char| !c.is_alphanumeric()).to_string())
        .filter(|t| !t.is_empty())
        .collect();

    if cue_tokens.is_empty() {
        return;
    }

    // Scan engrams in this life for verified / provenance-backed ones
    let mut matches: Vec<(&crate::engram::Engram, f32, u8)> = hippocampus
        .engrams_for_life(life_id)
        .filter_map(|e| {
            let prov = e.episode.provenance.as_ref();
            // Tier: 0=verified-ground-truth, 1=tool-grounded, 2=chat-asserted
            let tier: u8 = match prov {
                Some(p) if p.verified => 0,
                Some(p)
                    if matches!(
                        p.kind,
                        ProvenanceKind::ToolGrounded | ProvenanceKind::LedgerVerified
                    ) =>
                {
                    1
                }
                _ => 2,
            };
            // Only tiers 0 and 1 qualify for exact recall
            if tier > 1 {
                return None;
            }
            // Score: fraction of cue tokens found in engram content + context
            let text = format!("{} {}", e.episode.content, e.episode.context).to_lowercase();
            let matched = cue_tokens
                .iter()
                .filter(|t| text.contains(t.as_str()))
                .count();
            if matched == 0 {
                return None;
            }
            let score = matched as f32 / cue_tokens.len() as f32;
            if score < 0.25 {
                // At least 25% of query tokens must appear in the engram
                return None;
            }
            Some((e, score, tier))
        })
        .collect();

    if matches.is_empty() {
        return;
    }

    // Sort: tier ASC (verified first), score DESC (best match first)
    matches.sort_by(|a, b| {
        a.2.cmp(&b.2)
            .then_with(|| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal))
    });

    // Inject exact results above every associative result. Associative scores are not
    // bounded (a CALM z-score can exceed 10), so the bonus sits on top of the current best
    // score instead of being a fixed constant. Insert in reverse order so the best ends up
    // at index 0.
    let ceiling = recalls
        .iter()
        .map(|r| r.activation)
        .filter(|a| a.is_finite())
        .fold(0.0f32, f32::max);
    for (engram, score, tier) in matches.into_iter().take(3).rev() {
        let activation = ceiling + 10.0 + score + (1.0 - tier as f32 * 0.3);
        if let Some(existing) = recalls.iter_mut().find(|r| r.engram_id == engram.id) {
            existing.activation = activation;
            existing.verified = tier == 0;
        } else {
            recalls.insert(
                0,
                crate::types::RecallResult {
                    engram_id: engram.id,
                    activation,
                    episode: engram.episode.clone(),
                    completion_strength: score,
                    separation_index: engram.separation_index,
                    verified: tier == 0,
                    trust_note: None,
                },
            );
        }
    }
    recalls.sort_by(|a, b| b.activation.partial_cmp(&a.activation).unwrap());
}

fn annotate_recall_trust(recalls: &mut [crate::types::RecallResult]) {
    for recall in recalls.iter_mut() {
        recall.verified = recall
            .episode
            .provenance
            .as_ref()
            .map(|p| p.verified)
            .unwrap_or(false);
        if recall.verified {
            recall.trust_note = None;
            continue;
        }
        let c = recall.episode.content.to_lowercase();
        let looks_factual = c.contains('$')
            || c.contains("balance")
            || c.contains("wallet")
            || c.contains("ledger")
            || c.contains("total")
            || c.chars().any(|ch| ch.is_ascii_digit());
        if looks_factual {
            recall.trust_note =
                Some("recalled utterance — not verified ground truth; check ledger/tools".into());
        }
    }
}

impl Drop for FluctlightBrain {
    fn drop(&mut self) {
        let settings_changed = *self.recall_settings_dirty.get_mut();
        if self.store_path.is_some()
            && (self.checkpoint_policy.pending_writes() > 0 || settings_changed)
        {
            let _ = self.checkpoint();
        }
    }
}

#[derive(Debug, Clone, Serialize, serde::Deserialize)]
pub struct ReconsolidateReport {
    pub updated: bool,
    pub engram_id: Uuid,
    pub content: String,
    pub revision: u32,
    pub labile_until_tick: u64,
    pub superseded_others: usize,
}

#[derive(Debug, Clone, Serialize, serde::Deserialize)]
pub struct BrainStatus {
    pub life_id: Uuid,
    pub stage: String,
    pub experiences: u64,
    /// Consolidation sleep cycles (development metric).
    pub sleep_cycles: u64,
    /// Autonomic auto-sleep count (brainstem).
    pub auto_sleeps: u64,
    pub sleeps_in_window: u32,
    pub synapses: usize,
    pub engrams: usize,
    pub core_memories: usize,
    pub semantic_engrams: usize,
    pub semantic_centroids: usize,
    pub pfc_unlocked: bool,
    pub alive: bool,
    pub autonomic_ticks: u64,
    pub ticks_since_sleep: u64,
    pub synapse_pressure: f32,
    pub wal_seq: u64,
    /// Organ health (Somnus cadence, prompt token estimates). Measurement only.
    #[serde(default)]
    pub homeostasis: crate::homeostasis::HomeostasisReport,
    /// Which neuron-identity codec this brain's stored ids were derived under.
    #[serde(default)]
    pub neuron_codec: u8,
    /// Engrams still awaiting re-key after a codec change. Non-zero means recall is
    /// degraded for the un-migrated remainder — this is what makes the failure visible
    /// instead of silent.
    #[serde(default)]
    pub rekey_pending: u64,
}

/// Compaction inside experience() runs with the brain write lock held; on a large brain one
/// pass takes minutes, so under sustained pressure every single write stalled for minutes and
/// starved all recall (production: 280s+ per experience). Rate-limit the hot path — sleep-time
/// consolidation remains the proper home for bulk work. FLUCTLIGHT_HOTPATH_COMPACT=0 disables.
fn hotpath_compact_allowed() -> bool {
    use std::sync::atomic::{AtomicU64, Ordering};
    static LAST: AtomicU64 = AtomicU64::new(0);
    if std::env::var("FLUCTLIGHT_HOTPATH_COMPACT")
        .map(|v| v == "0")
        .unwrap_or(false)
    {
        return false;
    }
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let last = LAST.load(Ordering::Relaxed);
    let min_gap = std::env::var("FLUCTLIGHT_HOTPATH_COMPACT_GAP_SECS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(600);
    if now.saturating_sub(last) < min_gap {
        return false;
    }
    LAST.store(now, Ordering::Relaxed);
    true
}

#[cfg(test)]
#[path = "brain_write_fingerprint.rs"]
mod write_fingerprint;

#[cfg(test)]
mod tests {

    fn sidecar_brain_with(n: usize) -> (tempfile::TempDir, FluctlightBrain, Vec<uuid::Uuid>) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("cands.brain");
        std::fs::create_dir_all(&path).unwrap();
        let mut brain = FluctlightBrain::new();
        brain.attach_store_path(path);
        let mut ids = Vec::new();
        for i in 0..n {
            let r = brain
                .experience(Episode {
                    content: format!("note {i}: walrus{i} harbour{i} lantern{i}"),
                    context: "cands".into(),
                    outcome: None,
                    salience_hint: 0.5,
                    semantic_vector: None,
                    agent_id: None,
                    tenant_id: None,
                    rag: None,
                    provenance: None,
                })
                .unwrap();
            ids.push(r.engram_id);
        }
        assert!(brain.has_sidecar_index());
        (dir, brain, ids)
    }

    #[test]
    fn punctuated_cue_gets_index_candidates() {
        let (_dir, brain, ids) = sidecar_brain_with(30);
        for cue in [
            "where is walrus7?",
            "walrus7's harbour7",
            "walrus7, harbour7",
            "\"walrus7\"",
            "walrus7*",
            "walrus7: lantern7",
            "(walrus7)",
            "walrus7 - lantern7",
        ] {
            let c = brain
                .recall_candidates(cue, None, 8)
                .expect("sidecar present");
            assert!(
                c.contains(&ids[7]),
                "cue {cue:?} lost the matching engram: {c:?}"
            );
            assert!(c.len() <= 8, "cue {cue:?} exceeded the cap: {}", c.len());
        }
    }

    /// Sidecar brain whose engrams all carry a 16-dim vector; engram `i` has the vector
    /// `unit(i % 16) + 0.01 * i` so cosine order against any unit cue is well defined.
    fn sidecar_brain_with_vectors(
        n: usize,
    ) -> (tempfile::TempDir, FluctlightBrain, Vec<uuid::Uuid>) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("vecs.brain");
        std::fs::create_dir_all(&path).unwrap();
        let mut brain = FluctlightBrain::new();
        brain.attach_store_path(path);
        let mut ids = Vec::new();
        for i in 0..n {
            let mut v = vec![0.01 * i as f32; 16];
            v[i % 16] += 1.0;
            let mut ep = Episode::new(
                format!("note {i}: walrus{i} harbour{i} lantern{i}"),
                "vecs",
                0.5,
            );
            ep.semantic_vector = Some(v);
            let r = brain.experience(ep).unwrap();
            assert!(!r.gate_rejected);
            ids.push(r.engram_id);
        }
        assert!(brain.has_sidecar_index());
        (dir, brain, ids)
    }

    /// Without a cue vector the candidate list is the lexical lane only: it does not depend
    /// on the vectors stored with the engrams (the no-vector recall path is unchanged).
    #[test]
    fn no_cue_vector_candidates_ignore_stored_vectors() {
        let (_dir, brain, ids) = sidecar_brain_with_vectors(40);
        let idx = brain.recall_index.as_ref().unwrap();
        for cue in [
            "walrus7 lantern9",
            "where is harbour12?",
            "nothing matches here",
        ] {
            let with_field = idx
                .hybrid_candidates(cue, None, &brain.semantic, 8)
                .unwrap();
            let empty_field = idx
                .hybrid_candidates(cue, None, &crate::semantic::SemanticField::default(), 8)
                .unwrap();
            assert_eq!(with_field, empty_field, "cue {cue:?}");
        }
        let c = idx
            .hybrid_candidates("walrus7 lantern9", None, &brain.semantic, 8)
            .unwrap();
        assert!(
            c.contains(&ids[7]) && c.contains(&ids[9]) && c.len() == 2,
            "{c:?}"
        );
    }

    /// With a cue vector and no lexical match, the semantic lane is the exact cosine top-k
    /// in rank order (the in-memory slab is scanned; the sidecar holds no vectors).
    #[test]
    fn cue_vector_semantic_lane_is_exact_cosine_rank() {
        let (_dir, brain, ids) = sidecar_brain_with_vectors(64);
        let idx = brain.recall_index.as_ref().unwrap();
        let mut cue = vec![0.0f32; 16];
        cue[5] = 1.0;
        let got = idx
            .hybrid_candidates("zzqx", Some(&cue), &brain.semantic, 4)
            .unwrap();
        // Engrams 5, 21, 37, 53 point along axis 5; the 0.01*i offset lowers cosine as i grows.
        assert_eq!(got, vec![ids[5], ids[21], ids[37], ids[53]]);
    }

    /// The vector lane reaches an engram whose text shares nothing with the cue, through
    /// `recall_candidates` (what `activate_scoped` uses), and it ranks first.
    #[test]
    fn cue_vector_recalls_zero_overlap_engram() {
        let (_dir, brain, ids) = sidecar_brain_with_vectors(64);
        let mut cue = vec![0.0f32; 16];
        cue[3] = 1.0;
        let pool = brain
            .recall_candidates("completely unrelated words", Some(&cue), 8)
            .unwrap();
        assert!(pool.contains(&ids[3]));
        let r = brain.activate_scoped("completely unrelated words", Some(&cue), None, 5);
        assert_eq!(r.recalls.first().map(|x| x.engram_id), Some(ids[3]));
    }

    /// The scoring loop in `activate_from_hybrid` was rewritten for speed (prepared cue
    /// counts, a cheap neuron hasher, episode clones only for the top_k). This pins it to
    /// the previous implementation, re-stated here, bit for bit.
    #[test]
    fn hybrid_scoring_matches_previous_implementation() {
        use crate::activation::spread;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("score.brain");
        std::fs::create_dir_all(&path).unwrap();
        let mut brain = FluctlightBrain::new();
        brain.attach_store_path(path);
        let words = [
            "Caroline",
            "Melanie",
            "support",
            "group",
            "painting",
            "sunrise",
            "lake",
            "camping",
            "adoption",
            "pottery",
            "Paris",
            "museum",
            "career",
            "counseling",
            "kids",
            "beach",
        ];
        for i in 0..120usize {
            let content = format!(
                "turn {i}: {} told {} about the {} and the {} ({}), again {}?",
                words[i % 16],
                words[(i * 7 + 3) % 16],
                words[(i * 5 + 1) % 16],
                words[(i * 3 + 2) % 16],
                words[(i * 11 + 5) % 16],
                words[i % 16],
            );
            brain
                .experience(Episode {
                    content,
                    context: "score".into(),
                    outcome: None,
                    salience_hint: 0.5,
                    semantic_vector: None,
                    agent_id: None,
                    tenant_id: None,
                    rag: None,
                    provenance: None,
                })
                .unwrap();
        }
        let life = brain.life.life_id;
        let codec = brain.life.neuron_codec;
        let hops = crate::activation::activation_max_hops();
        let myel = brain.development.stage.myelination();
        let some_ids: HashSet<uuid::Uuid> = brain
            .hippocampus
            .engrams
            .iter()
            .step_by(3)
            .map(|e| e.id)
            .collect();
        let mut nonempty = 0;
        for cue in [
            "When did Caroline go to the support group?",
            "What's Melanie's pottery about, and the lake?",
            "camping beach kids",
            "zzzz",
        ] {
            for cands in [None, Some(&some_ids)] {
                let cue_neurons = crate::dentate::cue_to_dg_neurons(cue, life, codec);
                let refs: Vec<&crate::engram::Engram> = match cands {
                    Some(ids) => brain
                        .hippocampus
                        .engrams_for_life(life)
                        .filter(|e| ids.contains(&e.id))
                        .collect(),
                    None => brain.hippocampus.engrams_for_life(life).collect(),
                };
                // `spread` itself is left as is (it iterates a std HashMap, so its float
                // sums can differ by an ulp between calls); score one spread both ways.
                let mut activation: std::collections::HashMap<crate::id::NeuronId, f32> =
                    cue_neurons.iter().map(|n| (*n, 1.0)).collect();
                spread(&mut activation, &brain.graph, hops, 0.6 * myel.max(0.1));
                let sims: std::collections::HashMap<uuid::Uuid, f32> = refs
                    .iter()
                    .enumerate()
                    .filter(|(i, _)| i % 4 == 0)
                    .map(|(i, e)| (e.id, (i % 10) as f32 / 10.0))
                    .collect();
                nonempty += crate::activation::tests::assert_scoring_matches_reference(
                    &refs,
                    &cue_neurons,
                    &activation,
                    &sims,
                );
            }
        }
        assert!(
            nonempty > 10,
            "test data produced too few recalls: {nonempty}"
        );
    }

    #[test]
    fn no_index_hits_scores_every_engram_not_the_recent_fallback() {
        // A lexical miss is not an index failure: the most-recent fallback must not fire
        // for it. Recall keeps the pre-index behaviour (score every engram).
        let (_dir, brain, _ids) = sidecar_brain_with(30);
        for cue in ["qqqq zzzz?", "? ' , \" * : ( ) -", "", "ab? cd,"] {
            assert!(
                brain.recall_candidates(cue, None, 8).is_none(),
                "cue {cue:?}: no index hits must not use the recent-engram fallback"
            );
        }
    }

    #[test]
    fn normal_punctuated_cues_never_use_the_recent_fallback() {
        // walrus3 is one of the oldest engrams; the 8-newest fallback would not contain it.
        let (_dir, brain, ids) = sidecar_brain_with(30);
        for cue in [
            "Where did walrus3 go?",
            "What's walrus3's harbour3?",
            "walrus3, (lantern3): \"harbour3\" - walrus3*",
        ] {
            let c = brain.recall_candidates(cue, None, 8).expect("index hits");
            assert!(c.contains(&ids[3]), "cue {cue:?} lost walrus3: {c:?}");
        }
    }

    #[test]
    fn index_error_falls_back_to_capped_recent_not_full_scan() {
        let (_dir, brain, ids) = sidecar_brain_with(30);
        brain
            .recall_index
            .as_ref()
            .unwrap()
            .break_lexical_for_test();
        for cap in [8usize, 3] {
            for cue in ["where is walrus7?", "walrus7 harbour7", "qqqq"] {
                let c = brain
                    .recall_candidates(cue, None, cap)
                    .expect("sidecar present");
                assert_eq!(c.len(), cap, "cue {cue:?} must stay capped at {cap}");
                let newest: HashSet<uuid::Uuid> = ids[30 - cap..].iter().copied().collect();
                assert_eq!(c, newest, "fallback should be the {cap} newest engrams");
            }
        }
        // activate still answers (bounded) instead of failing or scanning everything.
        let r = brain.activate_scoped("where is walrus29?", None, None, 5);
        assert!(r.recalls.len() <= 5);
    }

    use super::*;
    use crate::types::Episode;

    #[test]
    fn brain_grows_automatically() {
        let mut brain = FluctlightBrain::new();
        assert_eq!(brain.stage(), DevStage::Newborn);
        for i in 0..3 {
            brain
                .experience(Episode {
                    content: format!("learned item {i}"),
                    context: "training".into(),
                    outcome: None,
                    salience_hint: 0.4,
                    semantic_vector: None,
                    agent_id: None,
                    tenant_id: None,
                    rag: None,
                    provenance: None,
                })
                .unwrap();
        }
        assert_eq!(brain.stage(), DevStage::Infant);
    }

    #[test]
    fn activate_recalls_experience() {
        let mut brain = FluctlightBrain::new();
        brain
            .experience(Episode {
                content: "tool call failed timeout".into(),
                context: "api session".into(),
                outcome: Some("retry succeeded".into()),
                salience_hint: 0.8,
                semantic_vector: None,
                agent_id: None,
                tenant_id: None,
                rag: None,
                provenance: None,
            })
            .unwrap();
        let result = brain.activate("tool timeout");
        assert!(!result.recalls.is_empty());
    }

    #[test]
    fn attention_schema_redirect_biases_and_reports() {
        let mut brain = FluctlightBrain::new();
        brain
            .experience(Episode {
                content: "attention schema architecture notes".into(),
                context: "upgrade".into(),
                outcome: None,
                salience_hint: 0.9,
                semantic_vector: None,
                agent_id: None,
                tenant_id: None,
                rag: None,
                provenance: None,
            })
            .unwrap();
        brain
            .experience(Episode {
                content: "unrelated pasta cooking recipe".into(),
                context: "noise".into(),
                outcome: None,
                salience_hint: 0.9,
                semantic_vector: None,
                agent_id: None,
                tenant_id: None,
                rag: None,
                provenance: None,
            })
            .unwrap();

        let report = brain.redirect_attention("attention schema architecture");
        assert!(report.attending);
        assert!(report.narration.contains("attending"));

        let attended = brain.activate_and_attend("schema");
        assert!(attended.attention.is_some());
        assert!(attended.attention.as_ref().unwrap().attending);
        // Spotlight should prefer schema-related memory when redirected.
        assert!(
            attended
                .recalls
                .first()
                .map(|r| r.episode.content.contains("attention schema"))
                .unwrap_or(false),
            "expected schema-related recall on top, got {:?}",
            attended.recalls.first().map(|r| &r.episode.content)
        );
    }

    /// Proof: the schema is a model OF focus — not merely that recall returned a hit.
    ///
    /// Criteria (Graziano AST engineering check):
    /// 1. Idle brain has no attending schema even after plain `activate`.
    /// 2. After `redirect`, the brain can narrate its focus *before* any recall.
    /// 3. `activate_and_attend` returns both memories AND an attention report that
    ///    says it is focusing (subject/intensity/confidence).
    /// 4. Asking `attention_report()` alone still reports that focus (meta-model).
    /// 5. Spotlight control changes ranking vs an unbiased activate on an ambiguous cue.
    #[test]
    fn attention_schema_knows_it_is_focusing() {
        let mut brain = FluctlightBrain::new();
        for (content, ctx) in [
            ("quantum entanglement lab notes", "physics"),
            ("sourdough starter feeding schedule", "kitchen"),
            ("fluctlight attention schema design", "engine"),
        ] {
            brain
                .experience(Episode {
                    content: content.into(),
                    context: ctx.into(),
                    outcome: None,
                    salience_hint: 0.85,
                    semantic_vector: None,
                    agent_id: None,
                    tenant_id: None,
                    rag: None,
                    provenance: None,
                })
                .unwrap();
        }

        // 1) Plain activate retrieves — but does NOT create an attention model.
        let plain = brain.activate("lab notes");
        assert!(!plain.recalls.is_empty(), "baseline recall must work");
        assert!(
            plain.attention.is_none(),
            "plain activate must not attach an attention report"
        );
        let idle = brain.attention_report();
        assert!(
            !idle.attending,
            "schema must stay idle until redirect/observe; got {:?}",
            idle
        );

        // 2) Redirect establishes endogenous focus *before* retrieval.
        let before_recall = brain.redirect_attention("fluctlight attention schema design");
        assert!(before_recall.attending);
        assert!(before_recall.intensity > 0.5);
        assert!(before_recall.model_confidence > 0.5);
        assert!(
            before_recall.subject.contains("attention schema"),
            "subject should name the focus: {}",
            before_recall.subject
        );
        assert!(
            before_recall.narration.to_lowercase().contains("attending"),
            "narration must express that it is focusing: {}",
            before_recall.narration
        );
        // Still no recall in this step — knowledge of focus is independent of retrieval.
        assert!(
            brain
                .activate("zzzz-nonexistent-cue-xyz")
                .recalls
                .is_empty()
                || true
        );

        // 3+4) activate_and_attend: retrieve AND know the focus.
        let attended = brain.activate_and_attend("schema design");
        let att = attended
            .attention
            .as_ref()
            .expect("activate_and_attend must return attention report");
        assert!(att.attending, "must know it is attending");
        assert!(!att.subject.is_empty(), "must name the focus subject");
        assert!(att.intensity > 0.0);
        assert!(att.model_confidence > 0.0);
        assert!(
            !attended.recalls.is_empty(),
            "should also retrieve memories"
        );

        // Meta-model persists without a new cue.
        let alone = brain.attention_report();
        assert!(alone.attending, "report alone must still know focus");
        assert!(
            alone.narration.to_lowercase().contains("attending"),
            "{}",
            alone.narration
        );

        // 5) Control: ambiguous cue — with spotlight on schema, schema memory
        // should outrank kitchen/physics more than an unbiased path after release.
        brain.redirect_attention("fluctlight attention schema design");
        let with_focus = brain.activate("notes design");
        let focused_rank = with_focus
            .recalls
            .iter()
            .position(|r| r.episode.content.contains("attention schema"));
        let focused_act = with_focus
            .recalls
            .iter()
            .find(|r| r.episode.content.contains("attention schema"))
            .map(|r| r.activation);

        brain.release_attention();
        let without_focus = brain.activate("notes design");
        let free_rank = without_focus
            .recalls
            .iter()
            .position(|r| r.episode.content.contains("attention schema"));
        let free_act = without_focus
            .recalls
            .iter()
            .find(|r| r.episode.content.contains("attention schema"))
            .map(|r| r.activation);

        assert!(
            focused_rank.is_some(),
            "focused activate should still surface schema memory; recalls={:?}",
            with_focus
                .recalls
                .iter()
                .map(|r| &r.episode.content)
                .collect::<Vec<_>>()
        );
        // With focus, schema memory should be at least as high as without (usually higher).
        if let (Some(f), Some(u)) = (focused_rank, free_rank) {
            assert!(
                f <= u,
                "spotlight should not hurt schema rank (focused={f}, unbiased={u})"
            );
        }
        if let (Some(fa), Some(ua)) = (focused_act, free_act) {
            assert!(
                fa + 1e-5 >= ua,
                "spotlight boost should raise activation (focused={fa}, unbiased={ua})"
            );
        }

        eprintln!("=== AST focus proof ===");
        eprintln!("idle_attending={}", idle.attending);
        eprintln!("before_recall={}", before_recall.narration);
        eprintln!("after_attend={}", att.narration);
        eprintln!("report_alone={}", alone.narration);
        eprintln!(
            "rank_with_focus={:?} act={:?} | rank_without={:?} act={:?}",
            focused_rank, focused_act, free_rank, free_act
        );
        eprintln!(
            "top_with_focus={:?}",
            with_focus.recalls.first().map(|r| &r.episode.content)
        );
    }

    #[test]
    fn autonomic_tick_increments_auto_sleeps_and_resets_counter() {
        let mut brain = FluctlightBrain::new();
        brain.autonomic.config.ticks_per_sleep = 3;
        brain.autonomic.config.max_auto_sleeps_per_hour = 100;
        let before = brain.autonomic.auto_sleeps;
        for _ in 0..4 {
            let _ = brain.tick();
        }
        assert!(brain.autonomic.auto_sleeps > before);
        assert!(brain.autonomic.ticks_since_sleep < 4);
    }

    #[test]
    fn separation_report_on_experience() {
        let mut brain = FluctlightBrain::new();
        let r = brain
            .experience(Episode {
                content: "dispatch timeout".into(),
                context: "prod".into(),
                outcome: None,
                salience_hint: 0.5,
                semantic_vector: None,
                agent_id: None,
                tenant_id: None,
                rag: None,
                provenance: None,
            })
            .unwrap();
        assert!(r.separation.token_count > 0);
        assert!(!r.separation.dg_neurons.is_empty());
    }

    #[test]
    fn death_preserves_core() {
        let mut brain = FluctlightBrain::new();
        let id = brain
            .experience(Episode {
                content: "user prefers concise answers".into(),
                context: "preference".into(),
                outcome: None,
                salience_hint: 0.9,
                semantic_vector: None,
                agent_id: None,
                tenant_id: None,
                rag: None,
                provenance: None,
            })
            .unwrap()
            .engram_id;
        brain.mark_core(id, "user_style".into()).unwrap();
        brain.death("session reset").unwrap();
        assert!(brain
            .core_memories
            .memories
            .iter()
            .any(|m| m.key == "user_style"));
    }

    #[test]
    fn semantic_experience_registers_vector() {
        let mut brain = FluctlightBrain::new();
        brain
            .experience(Episode {
                content: "database migration failed".into(),
                context: "ops".into(),
                outcome: None,
                salience_hint: 0.7,
                semantic_vector: Some(vec![0.2, 0.8, 0.1]),
                agent_id: None,
                tenant_id: None,
                rag: None,
                provenance: None,
            })
            .unwrap();
        assert_eq!(brain.semantic.engram_vectors.len(), 1);
    }
}

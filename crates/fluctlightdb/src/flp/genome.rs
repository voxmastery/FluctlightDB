//! Engram genomes: the persisted inputs from which an engram's neuron ensembles are re-grown.
//!
//! `derive.rs` documents the property this rests on: every neuron list on an engram is a pure
//! function of fields that are persisted anyway (episode text, `life_id`, `id`,
//! `encoded_at_tick`, the neuron codec, and the episode vector) plus the number of dentate
//! separators the write appended (0..=6). The FLCT5 pack therefore stores that count instead of
//! the lists, but only after re-growing them at checkpoint time and checking they are
//! bit-identical to the live ones. Anything that does not reproduce (re-keyed engrams, edited
//! ensembles, future write paths) is written out explicitly, so eliding is never lossy.

use uuid::Uuid;

use crate::dentate::{expand_granules, MAX_SEPARATOR_ATTEMPTS};
use crate::engram::Engram;
use crate::id::NeuronId;
use crate::tokenize::tokenize_rich;

/// Version of the derivation below. A pack records it; a build that derives differently must
/// keep this version's rules to read such packs.
pub(crate) const GENOME_VERSION: u8 = 1;

/// How an engram's three neuron lists are stored.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Genome {
    /// Dentate pattern separation path (`separate_episode`): `n_sep` separators appended;
    /// `sem` = the EC semantic projection of the episode vector is appended to `ec_neurons`.
    Separated { n_sep: u8, sem: bool },
    /// Vector fast-ingest path: `neurons == text EC`, no dentate code.
    FastIngest { sem: bool },
    /// Stored as-is.
    Explicit,
}

impl Genome {
    pub(crate) fn to_byte(self) -> u8 {
        match self {
            Genome::Separated { n_sep, sem } => (n_sep & 0x0f) | (u8::from(sem) << 4),
            Genome::FastIngest { sem } => 0x40 | (u8::from(sem) << 4),
            Genome::Explicit => 0x80,
        }
    }

    /// The EC semantic projection of the episode vector is the tail of `ec_neurons`.
    pub(crate) fn has_sem(self) -> bool {
        matches!(
            self,
            Genome::Separated { sem: true, .. } | Genome::FastIngest { sem: true }
        )
    }

    pub(crate) fn from_byte(b: u8) -> Option<Self> {
        let sem = b & 0x10 != 0;
        match b & 0xe0 {
            0x00 | 0x10 if u32::from(b & 0x0f) <= MAX_SEPARATOR_ATTEMPTS => {
                Some(Genome::Separated {
                    n_sep: b & 0x0f,
                    sem,
                })
            }
            0x40 | 0x50 if b & 0x0f == 0 => Some(Genome::FastIngest { sem }),
            0x80 if b == 0x80 => Some(Genome::Explicit),
            _ => None,
        }
    }
}

pub(crate) struct Derived {
    pub ec: Vec<NeuronId>,
    pub dg: Vec<NeuronId>,
    pub ca3: Vec<NeuronId>,
}

fn separator(codec: u8, engram_id: &str, attempt: u32, tick: &str) -> NeuronId {
    NeuronId::from_seeds_with(codec, &["sep", engram_id, &attempt.to_string(), tick])
}

/// Text-only part of the genome: EC tokens and the separator-free dentate code.
pub(crate) struct TextCode {
    ec: Vec<NeuronId>,
    dg_base: Vec<NeuronId>,
}

pub(crate) fn text_code(engram: &Engram, codec: u8) -> TextCode {
    let ep = &engram.episode;
    let rich = tokenize_rich(&ep.content, &ep.context, ep.outcome.as_deref());
    let ec = rich
        .iter()
        .map(|t| NeuronId::from_seeds_with(codec, &["ec", &t.surface]))
        .collect();
    let dg_base = expand_granules(&rich, engram.life_id, codec);
    TextCode { ec, dg_base }
}

/// Re-grow the three lists of `engram` (only its persisted fields are read) under `genome`.
pub(crate) fn derive(engram: &Engram, codec: u8, genome: Genome, text: &TextCode) -> Derived {
    let sem_tail = |sem: bool| -> Vec<NeuronId> {
        match (sem, engram.episode.semantic_vector.as_deref()) {
            (true, Some(v)) if !v.is_empty() => {
                crate::semantic::project_to_ec_neurons(v, engram.life_id, engram.id, codec)
            }
            _ => Vec::new(),
        }
    };
    match genome {
        Genome::Separated { n_sep, sem } => {
            let mut dg = text.dg_base.clone();
            if n_sep > 0 {
                let id = engram.id.to_string();
                let tick = engram.encoded_at_tick.to_string();
                for attempt in 0..u32::from(n_sep) {
                    dg.push(separator(codec, &id, attempt, &tick));
                }
            }
            let mut ca3 = dg.clone();
            for i in 0..dg.len().saturating_sub(1) {
                ca3.push(NeuronId::from_pair_with(codec, dg[i], dg[i + 1]));
            }
            if text.ec.len() >= 2 {
                ca3.push(NeuronId::from_pair_with(codec, text.ec[0], text.ec[1]));
            }
            ca3.sort_unstable();
            ca3.dedup();
            let mut ec = text.ec.clone();
            ec.extend(sem_tail(sem));
            Derived { ec, dg, ca3 }
        }
        Genome::FastIngest { sem } => {
            let mut ec = text.ec.clone();
            ec.extend(sem_tail(sem));
            Derived {
                ec,
                dg: Vec::new(),
                ca3: text.ec.clone(),
            }
        }
        Genome::Explicit => Derived {
            ec: engram.ec_neurons.clone(),
            dg: engram.dg_neurons.clone(),
            ca3: engram.neurons.clone(),
        },
    }
}

fn matches(engram: &Engram, d: &Derived) -> bool {
    d.ec == engram.ec_neurons && d.dg == engram.dg_neurons && d.ca3 == engram.neurons
}

/// The genome that reproduces `engram`'s lists exactly, or [`Genome::Explicit`], and the
/// number of text EC neurons. When the genome [`Genome::has_sem`], `ec_neurons[that..]` has
/// just been checked equal to the EC projection of the episode vector.
pub(crate) fn classify(engram: &Engram, codec: u8) -> (Genome, usize) {
    let text = text_code(engram, codec);
    (classify_with(engram, codec, &text), text.ec.len())
}

fn classify_with(engram: &Engram, codec: u8, text: &TextCode) -> Genome {
    let has_vector = engram
        .episode
        .semantic_vector
        .as_deref()
        .is_some_and(|v| !v.is_empty());
    let sem = has_vector && engram.ec_neurons.len() > text.ec.len();
    let candidate = if engram.dg_neurons.is_empty() && engram.neurons == text.ec {
        Genome::FastIngest { sem }
    } else {
        let extra = engram.dg_neurons.len().checked_sub(text.dg_base.len());
        match extra {
            Some(n)
                if n as u32 <= MAX_SEPARATOR_ATTEMPTS
                    && engram.dg_neurons[..text.dg_base.len()] == text.dg_base[..] =>
            {
                Genome::Separated {
                    n_sep: n as u8,
                    sem,
                }
            }
            _ => return Genome::Explicit,
        }
    };
    if matches(engram, &derive(engram, codec, candidate, text)) {
        candidate
    } else {
        Genome::Explicit
    }
}

/// Order-sensitive digest of neuron lists, to prove at load time that this build re-grew
/// exactly what the writer verified.
#[derive(Default)]
pub(crate) struct Digest(u64);

impl Digest {
    pub(crate) fn add(&mut self, id: &Uuid, lists: [&[NeuronId]; 3]) {
        let (hi, lo) = id.as_u64_pair();
        self.mix(hi);
        self.mix(lo);
        for list in lists {
            self.mix(list.len() as u64);
            for n in list {
                self.mix(n.0);
            }
        }
    }

    fn mix(&mut self, v: u64) {
        let mut z = (self.0 ^ v).wrapping_add(0x9E37_79B9_7F4A_7C15);
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        self.0 = z ^ (z >> 31);
    }

    pub(crate) fn value(&self) -> u64 {
        self.0
    }
}

//! CALM recall: Calibrated Adaptive Lexical + Memory-episode fusion.
//!
//! The ranking rule of a recall that carries a cue vector (the default
//! [`VectorRecallMode::Calm`]). Over the scored engrams, in episodic (write) order:
//!
//! ```text
//! s_i  = z(dense_i)                                   dense lane, z-scored over the scored set
//!      + WL * min(1, bm_max / TAU) * bm_i / bm_max    BM25 lane, gated by its own confidence
//!      + SPK * [the cue names speaker_i]              speaker-name lane
//! s'_i = s_i + A * max(s_prev(i), s_next(i))          temporal neighbours in the same stream
//! ```
//!
//! * `dense` is cosine or dot product ([`EmbeddingMetric`], a store setting). `z` uses the
//!   population standard deviation; a deviation of 1e-9 or less is replaced by 1 (all scores
//!   equal → all z = 0). An engram with no comparable vector gets the lowest z of the set.
//! * `bm` is Okapi BM25 (k1 = 1.2, b = 0.75, idf = ln(1 + (N - df + 0.5) / (df + 0.5)), avgdl
//!   over every engram) on [`lexical_terms`]: lower-cased ASCII alphanumeric runs (ASCII `'`
//!   removed first), stopwords and 1-character runs dropped, light suffix stemming. The lane
//!   is added only when some engram matches (`bm_max > 0`); the gate keeps a lone weak match
//!   from outweighing the dense lane.
//! * The speaker of an engram is a leading `Name:` of its text, parsed once when the engram
//!   is written ([`parse_speaker`]). It is "named" when the lower-cased cue contains the
//!   lower-cased name between word boundaries (Python `re` `\b` semantics).
//! * Neighbours are the previous and next engram of the same stream, where a stream is
//!   `(agent_id, tenant_id, context)`: consecutive writes of one session. An engram with no
//!   neighbour adds `A * min(s)`. All neighbour terms use the scores before propagation.
//! * Ties keep episodic order.
//!
//! WL = 2, TAU = 8, SPK = 0.5, A = 0.3 were picked on a development split of held-out LoCoMo
//! questions, never on the M1 cue set or the held-out test split; `benchmarks/results/
//! retrieval_calm_2026-12-13.md` has the measurements. The formula and constants match the
//! offline reference implementation that produced them (its `S()` function), including the
//! `min(s)` floor for an engram without neighbours.
//!
//! [`CalmIndex`] is the derived per-store state behind the lanes: BM25 postings (tf, df,
//! document lengths), stream neighbour links, and the speaker of every engram. It is not
//! stored: it is built from the hippocampus on first use (the first CALM recall, or the
//! first write with a vector while CALM is on, so text-only stores never build it), then
//! extended in O(1) per write and reconciled with the hippocampus before every use, so
//! forget, sleep, compaction and imports cannot leave it stale. The speakers are also
//! persisted in the FLCT5 pack (`hip.speaker`) so a reopened store keeps the names parsed at
//! write time; a pack without that section (any store written before it existed, or a v4
//! segment directory) re-parses them from the text.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use uuid::Uuid;

use crate::engram::Engram;
use crate::semantic::SemanticField;
use crate::vector_slab::{norm, similarity, EmbeddingMetric};

/// Weight of the BM25 lane (WL).
pub const CALM_LEXICAL_WEIGHT: f64 = 2.0;
/// BM25 score at which the lexical lane reaches full weight (TAU).
pub const CALM_LEXICAL_TAU: f64 = 8.0;
/// Boost of an engram whose speaker the cue names (SPK).
pub const CALM_SPEAKER_WEIGHT: f64 = 0.5;
/// Weight of the best same-stream neighbour's score (A).
pub const CALM_NEIGHBOUR_WEIGHT: f64 = 0.3;
/// BM25 term-frequency saturation.
pub const BM25_K1: f64 = 1.2;
/// BM25 document-length normalisation.
pub const BM25_B: f64 = 0.75;
/// Longest accepted speaker name, in characters.
pub const MAX_SPEAKER_CHARS: usize = 48;
/// Most words a speaker name may have.
pub const MAX_SPEAKER_WORDS: usize = 4;

/// The four CALM weights. [`Default`] is the shipped configuration.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CalmWeights {
    pub lexical: f64,
    pub tau: f64,
    pub speaker: f64,
    pub neighbour: f64,
}

impl Default for CalmWeights {
    fn default() -> Self {
        Self {
            lexical: CALM_LEXICAL_WEIGHT,
            tau: CALM_LEXICAL_TAU,
            speaker: CALM_SPEAKER_WEIGHT,
            neighbour: CALM_NEIGHBOUR_WEIGHT,
        }
    }
}

/// How a recall that carries a cue vector is ranked (a store setting).
///
/// * `Calm` (default): the rule in the module docs.
/// * `Legacy`: the blend used before CALM, `0.82 * cosine + 0.12 * cue overlap + 0.06 *
///   normalised graph spread` over the hybrid FTS5 + vector candidates. Rankings are those of
///   the previous release for the same store and cue. It always uses cosine.
///
/// Recalls without a cue vector are not affected by this setting.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum VectorRecallMode {
    #[default]
    Calm,
    Legacy,
}

impl VectorRecallMode {
    /// Canonical lower-case name (`"calm"` or `"legacy"`).
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Calm => "calm",
            Self::Legacy => "legacy",
        }
    }

    /// Case-insensitive `calm` / `legacy`.
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "calm" => Some(Self::Calm),
            "legacy" => Some(Self::Legacy),
            _ => None,
        }
    }
}

impl std::fmt::Display for VectorRecallMode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

impl std::str::FromStr for VectorRecallMode {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse(s).ok_or_else(|| format!("unknown recall mode {s:?} (calm | legacy)"))
    }
}

/// Recall settings set explicitly on a store. `None` means "not set": the process default
/// applies (`FLUCTLIGHT_EMBEDDING_METRIC`, `FLUCTLIGHT_RECALL_MODE`, read once when the brain
/// is created or opened; otherwise cosine and calm). Only explicitly set values are
/// persisted, in the checkpoint manifest.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RecallSettings {
    pub embedding_metric: Option<EmbeddingMetric>,
    pub recall_mode: Option<VectorRecallMode>,
}

// ── Text ────────────────────────────────────────────────────────────────────────────────

/// Stopwords of the lexical lane, identical to the frozen M1 normaliser
/// (`benchmarks/paraphrase/lexnorm.py`), including `aren't`, which can never match because
/// apostrophes are removed before tokens are cut.
const STOPWORDS: &str = "\
    a about above after again against all also am an and any are aren't as at be because been \
    before being below between both but by can could d did didn do does doesn doing don down \
    during each few for from further get go going got had has have having he her here hers \
    herself hey hi him himself his how i if in into is isn it its itself just like ll lot lots \
    m many me more most much my myself no nor not now o of off oh on once one only or other \
    our ours ourselves out over own re really s same she should so some such t than that the \
    their theirs them themselves then there these they thing things this those through to too \
    under until up ve very was wasn way we well were weren what when where which while who \
    whom why will with won would wow y yeah yes you your yours yourself yourselves";

/// Suffixes stripped by [`stem`], first match wins.
const SUFFIXES: [&str; 21] = [
    "ational", "ization", "fulness", "ousness", "iveness", "ations", "ation", "ments", "ment",
    "ness", "ings", "ing", "edly", "ied", "ies", "ers", "er", "ed", "ly", "es", "s",
];

fn is_stopword(token: &str) -> bool {
    static SET: std::sync::OnceLock<HashSet<&'static str>> = std::sync::OnceLock::new();
    SET.get_or_init(|| STOPWORDS.split_whitespace().collect())
        .contains(token)
}

/// Light suffix stemmer of the lexical lane (ASCII tokens).
///
/// Strips the first suffix of [`SUFFIXES`] that leaves at least 3 characters, then collapses
/// a doubled final consonant other than `l`/`s` (`runn` → `run`) of a token of 4+ characters,
/// then drops a final `e` of a token of 4+ characters.
pub fn stem(token: &str) -> String {
    let mut t = token;
    for suffix in SUFFIXES {
        if t.len() >= suffix.len() + 3 && t.ends_with(suffix) {
            t = &t[..t.len() - suffix.len()];
            break;
        }
    }
    let mut out = t.to_string();
    let b = out.as_bytes();
    if b.len() >= 4 && b[b.len() - 1] == b[b.len() - 2] && !b"aeiouls".contains(&b[b.len() - 1]) {
        out.pop();
    }
    if out.len() >= 4 && out.ends_with('e') {
        out.pop();
    }
    out
}

/// Terms of `text` for the BM25 lane, in text order, repeats kept (they are term counts).
///
/// Lower-case (Unicode), delete ASCII `'`, cut maximal runs of `[a-z0-9]` (every other
/// character separates), drop runs of one character and stopwords, then [`stem`].
pub fn lexical_terms(text: &str) -> Vec<String> {
    let lower = text.to_lowercase();
    let mut out = Vec::new();
    let mut cur = String::new();
    let flush = |cur: &mut String, out: &mut Vec<String>| {
        if cur.len() > 1 && !is_stopword(cur) {
            out.push(stem(cur));
        }
        cur.clear();
    };
    for c in lower.chars() {
        if c.is_ascii_lowercase() || c.is_ascii_digit() {
            cur.push(c);
        } else if c != '\'' && !cur.is_empty() {
            flush(&mut cur, &mut out);
        }
    }
    if !cur.is_empty() {
        flush(&mut cur, &mut out);
    }
    out
}

/// The speaker of a text written as `Name: words`, if it has one.
///
/// The name is everything before the first `:` (leading whitespace skipped, trailing
/// whitespace trimmed) when: the `:` is followed by whitespace or ends the text, the name has
/// 1 to [`MAX_SPEAKER_CHARS`] characters and at most [`MAX_SPEAKER_WORDS`] space-separated
/// words, starts with a letter, and holds only letters, digits, spaces and `. ' ’ - _`.
/// So `Caroline: hi` has speaker `Caroline`; `https://x`, `10:30 call`, `[ctx: a] b` and a
/// colon after a long sentence have none.
pub fn parse_speaker(content: &str) -> Option<&str> {
    let s = content.trim_start();
    let (colon, _) = s
        .char_indices()
        .take(MAX_SPEAKER_CHARS + 8)
        .find(|&(_, c)| c == ':' || c == '\n')
        .filter(|&(_, c)| c == ':')?;
    let rest = &s[colon + 1..];
    if !(rest.is_empty() || rest.starts_with(char::is_whitespace)) {
        return None;
    }
    let name = s[..colon].trim_end();
    let first = name.chars().next()?;
    if !first.is_alphabetic()
        || name.chars().count() > MAX_SPEAKER_CHARS
        || !name
            .chars()
            .all(|c| c.is_alphanumeric() || matches!(c, ' ' | '.' | '\'' | '’' | '-' | '_'))
        || name.split(' ').filter(|w| !w.is_empty()).count() > MAX_SPEAKER_WORDS
    {
        return None;
    }
    Some(name)
}

/// Python `re` `\w` for `str` patterns: alphanumeric or underscore.
fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// Does `cue_lower` contain `name_lower` between word boundaries, with the semantics of
/// Python's `re.search(r"\b" + re.escape(name) + r"\b", cue)`? Both already lower-cased.
pub fn names_speaker(cue_lower: &str, name_lower: &str) -> bool {
    if name_lower.is_empty() {
        return false;
    }
    let first_word = name_lower.chars().next().is_some_and(is_word_char);
    let last_word = name_lower.chars().next_back().is_some_and(is_word_char);
    cue_lower.match_indices(name_lower).any(|(start, m)| {
        let before = cue_lower[..start]
            .chars()
            .next_back()
            .is_some_and(is_word_char);
        let after = cue_lower[start + m.len()..]
            .chars()
            .next()
            .is_some_and(is_word_char);
        before != first_word && last_word != after
    })
}

// ── Index ───────────────────────────────────────────────────────────────────────────────

const NONE: u32 = u32::MAX;

/// One engram of the current life, in write order (slot order).
#[derive(Debug, Clone)]
struct Doc {
    id: Uuid,
    /// Index in `hippocampus.engrams` as of the last sync.
    pos: u32,
    alive: bool,
    stream: u32,
    speaker: u32,
    prev: u32,
    next: u32,
    len: u32,
    terms: Box<[(u32, u32)]>,
}

#[derive(Debug, Clone, Default)]
struct Speakers {
    names: Vec<Arc<str>>,
    lower: Vec<Box<str>>,
    by_name: HashMap<Arc<str>, u32>,
    by_first_word: HashMap<Box<str>, Vec<u32>>,
}

impl Speakers {
    fn intern(&mut self, name: &str) -> u32 {
        if let Some(&id) = self.by_name.get(name) {
            return id;
        }
        let id = self.names.len() as u32;
        let name: Arc<str> = Arc::from(name);
        let lower = name.to_lowercase();
        let first: String = lower.chars().take_while(|&c| is_word_char(c)).collect();
        self.by_first_word
            .entry(first.into_boxed_str())
            .or_default()
            .push(id);
        self.names.push(name.clone());
        self.lower.push(lower.into_boxed_str());
        self.by_name.insert(name, id);
        id
    }

    /// Per speaker id: does the cue name it? O(cue length + candidate names).
    fn named_in(&self, cue: &str) -> Vec<bool> {
        let mut named = vec![false; self.names.len()];
        if self.names.is_empty() {
            return named;
        }
        let cue = cue.to_lowercase();
        let mut start: Option<usize> = None;
        // A name starts with a letter, so a match can only start where a word run starts,
        // and there the leading `\b` holds; the run must equal the name's first word.
        let check = |s: usize, e: usize, named: &mut Vec<bool>| {
            if let Some(ids) = self.by_first_word.get(&cue[s..e]) {
                for &id in ids {
                    let name = &self.lower[id as usize];
                    if cue[s..].starts_with(&**name) && boundary_after(&cue, s + name.len()) {
                        named[id as usize] = true;
                    }
                }
            }
        };
        for (i, c) in cue.char_indices() {
            match (is_word_char(c), start) {
                (true, None) => start = Some(i),
                (false, Some(s)) => {
                    check(s, i, &mut named);
                    start = None;
                }
                _ => {}
            }
        }
        if let Some(s) = start {
            check(s, cue.len(), &mut named);
        }
        named
    }
}

/// Is there a `\b` at byte `end` of `cue` (the match ends there)?
fn boundary_after(cue: &str, end: usize) -> bool {
    let before = cue[..end].chars().next_back().is_some_and(is_word_char);
    let after = cue[end..].chars().next().is_some_and(is_word_char);
    before != after
}

type StreamKey = (Option<String>, Option<String>, String);

/// Derived per-store state of CALM recall; see the module docs.
#[derive(Debug, Clone, Default)]
pub struct CalmIndex {
    built: bool,
    /// Everything must be rebuilt before the next use (contents changed wholesale).
    rebuild: bool,
    life_id: Uuid,
    /// Engrams whose text changed in place since the last sync.
    content_dirty: HashSet<Uuid>,
    synced_len: usize,
    synced_first: Option<Uuid>,
    synced_last: Option<Uuid>,
    docs: Vec<Doc>,
    live: usize,
    by_id: HashMap<Uuid, u32>,
    streams: HashMap<StreamKey, u32>,
    stream_tail: Vec<u32>,
    speakers: Speakers,
    terms: HashMap<Box<str>, u32>,
    postings: Vec<Vec<(u32, u32)>>,
    total_len: u64,
    /// Speakers restored from a checkpoint (engram id → name or none), used by the next
    /// build for the engrams they cover.
    seeded_speakers: Option<HashMap<Uuid, Option<Arc<str>>>>,
}

/// One ranked engram of a CALM recall: its id, its index in `hippocampus.engrams` as of the
/// last sync, and its score.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CalmHit {
    pub id: Uuid,
    pub pos: usize,
    pub score: f32,
}

impl CalmIndex {
    /// Speakers restored from a checkpoint; the next build uses them for the engrams they
    /// cover instead of parsing the text again.
    pub(crate) fn seed_speakers(&mut self, seeded: HashMap<Uuid, Option<Arc<str>>>) {
        self.seeded_speakers = Some(seeded);
        self.rebuild = true;
    }

    /// Text of `id` changed in place (reconsolidation): re-tokenise it and re-parse its
    /// speaker at the next sync.
    pub(crate) fn mark_content_changed(&mut self, id: Uuid) {
        if self.built {
            self.content_dirty.insert(id);
        } else if let Some(seeded) = self.seeded_speakers.as_mut() {
            // Not built yet: the first build parses the new text instead of reusing a
            // speaker restored from the checkpoint for the old text.
            seeded.remove(&id);
        }
    }

    /// Contents changed wholesale (an import replaced engrams): rebuild at the next sync.
    pub(crate) fn invalidate(&mut self) {
        self.rebuild = true;
    }

    /// Has the index been built (it is then kept current by every write)?
    pub(crate) fn is_built(&self) -> bool {
        self.built
    }

    /// Is the index current for `engrams` without any work? (O(1).)
    pub(crate) fn is_current(&self, engrams: &[Engram], life_id: Uuid) -> bool {
        self.built
            && !self.rebuild
            && self.life_id == life_id
            && self.content_dirty.is_empty()
            && engrams.len() == self.synced_len
            && engrams.first().map(|e| e.id) == self.synced_first
            && engrams.last().map(|e| e.id) == self.synced_last
    }

    /// Bring the index up to date with `engrams` (the hippocampus, in write order).
    ///
    /// Writes only ever append to the hippocampus and removals keep the order of the rest, so
    /// an unchanged first id and unchanged id at the last synced position mean "only
    /// appended": O(new engrams). Anything else (forget, sleep pruning, compaction) is
    /// reconciled by id in O(engrams); an order the index cannot explain is rebuilt.
    pub(crate) fn sync(&mut self, engrams: &[Engram], life_id: Uuid) {
        if self.is_current(engrams, life_id) {
            return;
        }
        if !self.built || self.rebuild || self.life_id != life_id {
            self.rebuild_from(engrams, life_id);
            return;
        }
        let n = engrams.len();
        let appended_only = n >= self.synced_len
            && (self.synced_len == 0
                || (Some(engrams[0].id) == self.synced_first
                    && Some(engrams[self.synced_len - 1].id) == self.synced_last));
        if appended_only {
            for (pos, e) in engrams.iter().enumerate().skip(self.synced_len) {
                if e.life_id == life_id {
                    self.append(e, pos, None);
                }
            }
        } else if !self.reconcile(engrams) {
            self.rebuild_from(engrams, life_id);
            return;
        }
        if self.docs.len() > 1024 && self.docs.len() > 2 * self.live {
            self.rebuild_from(engrams, life_id);
            return;
        }
        self.refresh_dirty(engrams);
        self.mark_synced(engrams);
    }

    fn mark_synced(&mut self, engrams: &[Engram]) {
        self.synced_len = engrams.len();
        self.synced_first = engrams.first().map(|e| e.id);
        self.synced_last = engrams.last().map(|e| e.id);
    }

    fn rebuild_from(&mut self, engrams: &[Engram], life_id: Uuid) {
        // Speakers stick to their engram: keep what was parsed at write time (or restored
        // from the checkpoint) unless the text changed since.
        let mut known: HashMap<Uuid, Option<Arc<str>>> =
            self.seeded_speakers.take().unwrap_or_default();
        for d in self.docs.iter().filter(|d| d.alive) {
            let name = (d.speaker != NONE).then(|| self.speakers.names[d.speaker as usize].clone());
            known.insert(d.id, name);
        }
        for id in &self.content_dirty {
            known.remove(id);
        }
        *self = CalmIndex {
            built: true,
            life_id,
            ..CalmIndex::default()
        };
        for (pos, e) in engrams.iter().enumerate() {
            if e.life_id == life_id {
                let speaker = known.remove(&e.id);
                self.append(e, pos, speaker);
            }
        }
        self.mark_synced(engrams);
    }

    /// Re-align with `engrams` after removals: drop the docs whose engram is gone, then check
    /// the survivors are in the same order and every new engram comes after them. False when
    /// the order cannot be explained (the caller rebuilds).
    fn reconcile(&mut self, engrams: &[Engram]) -> bool {
        let life_id = self.life_id;
        let present: HashSet<Uuid> = engrams
            .iter()
            .filter(|e| e.life_id == life_id)
            .map(|e| e.id)
            .collect();
        let gone: Vec<u32> = (0..self.docs.len() as u32)
            .filter(|&s| {
                self.docs[s as usize].alive && !present.contains(&self.docs[s as usize].id)
            })
            .collect();
        for s in gone {
            self.remove_slot(s);
        }
        let order: Vec<u32> = (0..self.docs.len() as u32)
            .filter(|&s| self.docs[s as usize].alive)
            .collect();
        let mut k = 0usize;
        for (pos, e) in engrams.iter().enumerate() {
            if e.life_id != life_id {
                continue;
            }
            if k < order.len() {
                let slot = order[k] as usize;
                if self.docs[slot].id != e.id {
                    return false;
                }
                self.docs[slot].pos = pos as u32;
                k += 1;
            } else {
                if self.by_id.contains_key(&e.id) {
                    return false;
                }
                self.append(e, pos, None);
            }
        }
        k == order.len()
    }

    fn refresh_dirty(&mut self, engrams: &[Engram]) {
        if self.content_dirty.is_empty() {
            return;
        }
        let dirty: Vec<Uuid> = self.content_dirty.drain().collect();
        for id in dirty {
            let Some(&slot) = self.by_id.get(&id) else {
                continue;
            };
            let pos = self.docs[slot as usize].pos as usize;
            let Some(e) = engrams.get(pos).filter(|e| e.id == id) else {
                self.rebuild = true;
                continue;
            };
            self.unpost(slot);
            let (len, terms) = self.post(slot, &e.episode.content);
            let speaker = parse_speaker(&e.episode.content)
                .map(|n| self.speakers.intern(n))
                .unwrap_or(NONE);
            let d = &mut self.docs[slot as usize];
            d.len = len;
            d.terms = terms;
            d.speaker = speaker;
        }
    }

    /// Index `e` (at `pos` in the hippocampus) as the newest engram of its stream.
    /// `speaker`: `Some(name or none)` when already known, `None` to parse the text.
    fn append(&mut self, e: &Engram, pos: usize, speaker: Option<Option<Arc<str>>>) {
        if self.by_id.contains_key(&e.id) {
            return;
        }
        let slot = self.docs.len() as u32;
        let key: StreamKey = (
            e.episode.agent_id.clone(),
            e.episode.tenant_id.clone(),
            e.episode.context.clone(),
        );
        let next_stream = self.stream_tail.len() as u32;
        let stream = *self.streams.entry(key).or_insert(next_stream);
        if stream == next_stream {
            self.stream_tail.push(NONE);
        }
        let prev = self.stream_tail[stream as usize];
        if prev != NONE {
            self.docs[prev as usize].next = slot;
        }
        self.stream_tail[stream as usize] = slot;
        let speaker = match speaker {
            Some(Some(name)) => self.speakers.intern(&name),
            Some(None) => NONE,
            None => parse_speaker(&e.episode.content)
                .map(|n| self.speakers.intern(n))
                .unwrap_or(NONE),
        };
        let (len, terms) = self.post(slot, &e.episode.content);
        self.docs.push(Doc {
            id: e.id,
            pos: pos as u32,
            alive: true,
            stream,
            speaker,
            prev,
            next: NONE,
            len,
            terms,
        });
        self.by_id.insert(e.id, slot);
        self.live += 1;
    }

    /// Add the postings of `content` for `slot`; returns its length and (term, tf) list.
    fn post(&mut self, slot: u32, content: &str) -> (u32, Box<[(u32, u32)]>) {
        let tokens = lexical_terms(content);
        let len = tokens.len() as u32;
        let mut ids: Vec<u32> = Vec::with_capacity(tokens.len());
        for t in tokens {
            let next_id = self.postings.len() as u32;
            let id = match self.terms.get(t.as_str()) {
                Some(&id) => id,
                None => {
                    self.terms.insert(t.into_boxed_str(), next_id);
                    self.postings.push(Vec::new());
                    next_id
                }
            };
            ids.push(id);
        }
        ids.sort_unstable();
        let mut tf: Vec<(u32, u32)> = Vec::new();
        for id in ids {
            match tf.last_mut() {
                Some((term, n)) if *term == id => *n += 1,
                _ => tf.push((id, 1)),
            }
        }
        for &(term, n) in &tf {
            let list = &mut self.postings[term as usize];
            match list.last() {
                Some(&(last, _)) if last > slot => {
                    let at = list.partition_point(|&(s, _)| s < slot);
                    list.insert(at, (slot, n));
                }
                _ => list.push((slot, n)),
            }
        }
        self.total_len += u64::from(len);
        (len, tf.into_boxed_slice())
    }

    fn unpost(&mut self, slot: u32) {
        let terms = std::mem::take(&mut self.docs[slot as usize].terms);
        for &(term, _) in terms.iter() {
            let list = &mut self.postings[term as usize];
            if let Ok(i) = list.binary_search_by_key(&slot, |&(s, _)| s) {
                list.remove(i);
            }
        }
        self.total_len -= u64::from(self.docs[slot as usize].len);
        self.docs[slot as usize].len = 0;
    }

    fn remove_slot(&mut self, slot: u32) {
        if !self.docs[slot as usize].alive {
            return;
        }
        self.unpost(slot);
        let (prev, next, stream, id) = {
            let d = &self.docs[slot as usize];
            (d.prev, d.next, d.stream, d.id)
        };
        if prev != NONE {
            self.docs[prev as usize].next = next;
        }
        if next != NONE {
            self.docs[next as usize].prev = prev;
        }
        if self.stream_tail[stream as usize] == slot {
            self.stream_tail[stream as usize] = prev;
        }
        let d = &mut self.docs[slot as usize];
        d.alive = false;
        d.prev = NONE;
        d.next = NONE;
        self.by_id.remove(&id);
        self.live -= 1;
    }

    /// Number of indexed engrams (current life).
    pub fn len(&self) -> usize {
        self.live
    }

    pub fn is_empty(&self) -> bool {
        self.live == 0
    }

    /// Speaker parsed for engram `id` (when indexed and it has one).
    pub fn speaker_of(&self, id: &Uuid) -> Option<&str> {
        let d = &self.docs[*self.by_id.get(id)? as usize];
        (d.speaker != NONE).then(|| &*self.speakers.names[d.speaker as usize])
    }

    /// Previous and next engram of `id` in its stream.
    pub fn neighbours_of(&self, id: &Uuid) -> Option<(Option<Uuid>, Option<Uuid>)> {
        let d = &self.docs[*self.by_id.get(id)? as usize];
        let link = |s: u32| (s != NONE).then(|| self.docs[s as usize].id);
        Some((link(d.prev), link(d.next)))
    }

    /// BM25 score of every engram matching a term of `cue`, keyed by slot.
    fn bm25(&self, cue: &str) -> HashMap<u32, f64> {
        let mut scores: HashMap<u32, f64> = HashMap::new();
        if self.live == 0 || self.total_len == 0 {
            return scores;
        }
        let n = self.live as f64;
        let avgdl = self.total_len as f64 / n;
        let mut seen: HashSet<u32> = HashSet::new();
        for t in lexical_terms(cue) {
            let Some(&term) = self.terms.get(t.as_str()) else {
                continue;
            };
            if !seen.insert(term) {
                continue;
            }
            let list = &self.postings[term as usize];
            if list.is_empty() {
                continue;
            }
            let df = list.len() as f64;
            let idf = (1.0 + (n - df + 0.5) / (df + 0.5)).ln();
            for &(slot, tf) in list {
                let tf = f64::from(tf);
                let dl = f64::from(self.docs[slot as usize].len);
                let w = idf * tf * (BM25_K1 + 1.0)
                    / (tf + BM25_K1 * (1.0 - BM25_B + BM25_B * dl / avgdl));
                *scores.entry(slot).or_insert(0.0) += w;
            }
        }
        scores
    }

    /// Rank the engrams for a recall with `cue` and `cue_vector`; `None` when no indexed
    /// engram has a vector comparable to the cue (the caller then uses the legacy path).
    ///
    /// Up to `exact_max` engrams (0 = no limit) every engram is scored, which is the rule in
    /// the module docs exactly. Above it, the scored set is the `candidate_cap` best of the
    /// dense lane, the `candidate_cap` best of the BM25 lane, and their stream neighbours;
    /// the z-score and `bm_max` are then taken over that set.
    ///
    /// The index must be current ([`Self::sync`]).
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn rank(
        &self,
        cue: &str,
        cue_vector: &[f32],
        semantic: &SemanticField,
        metric: EmbeddingMetric,
        weights: &CalmWeights,
        top_k: usize,
        exact_max: usize,
        candidate_cap: usize,
    ) -> Option<Vec<CalmHit>> {
        if self.live == 0 || cue_vector.is_empty() || top_k == 0 {
            return None;
        }
        let cue_norm = match metric {
            EmbeddingMetric::Cosine => norm(cue_vector),
            EmbeddingMetric::Dot => 0.0,
        };
        let slab = &semantic.engram_vectors;
        let dense_of = |id: &Uuid| -> Option<f32> {
            let (row, row_norm) = slab.get_with_norm(id)?;
            similarity(metric, cue_vector, cue_norm, row, row_norm)
        };
        let bm = self.bm25(cue);

        // The scored set, in slot (write) order.
        let mut dense_known: HashMap<u32, Option<f32>> = HashMap::new();
        let universe: Vec<u32> = if exact_max == 0 || self.live <= exact_max {
            (0..self.docs.len() as u32)
                .filter(|&s| self.docs[s as usize].alive)
                .collect()
        } else {
            let cap = candidate_cap.max(top_k);
            let mut set: HashSet<u32> = HashSet::new();
            for (id, sim) in crate::index::semantic_top_k_scored(semantic, cue_vector, cap, metric)
            {
                if let Some(&s) = self.by_id.get(&id) {
                    dense_known.insert(s, Some(sim));
                    set.insert(s);
                }
            }
            let mut lex: Vec<(u32, f64)> = bm.iter().map(|(&s, &v)| (s, v)).collect();
            let by_score = |a: &(u32, f64), b: &(u32, f64)| b.1.total_cmp(&a.1).then(a.0.cmp(&b.0));
            if lex.len() > cap {
                lex.select_nth_unstable_by(cap - 1, by_score);
                lex.truncate(cap);
            }
            set.extend(lex.iter().map(|&(s, _)| s));
            let core: Vec<u32> = set.iter().copied().collect();
            for s in core {
                let d = &self.docs[s as usize];
                for nb in [d.prev, d.next] {
                    if nb != NONE {
                        set.insert(nb);
                    }
                }
            }
            let mut v: Vec<u32> = set.into_iter().collect();
            v.sort_unstable();
            v
        };
        let mut at = vec![NONE; self.docs.len()];
        for (i, &s) in universe.iter().enumerate() {
            at[s as usize] = i as u32;
        }
        let dense: Vec<Option<f32>> = universe
            .iter()
            .map(|s| match dense_known.get(s) {
                Some(&d) => d,
                None => dense_of(&self.docs[*s as usize].id),
            })
            .collect();
        if dense.iter().all(Option::is_none) {
            return None;
        }
        let lexical: Vec<f64> = universe
            .iter()
            .map(|s| bm.get(s).copied().unwrap_or(0.0))
            .collect();
        let named = self.speakers.named_in(cue);
        let speaker_named: Vec<bool> = universe
            .iter()
            .map(|&s| {
                let sp = self.docs[s as usize].speaker;
                sp != NONE && named[sp as usize]
            })
            .collect();
        let link = |s: u32| -> Option<usize> {
            (s != NONE && at[s as usize] != NONE).then(|| at[s as usize] as usize)
        };
        let prev: Vec<Option<usize>> = universe
            .iter()
            .map(|&s| link(self.docs[s as usize].prev))
            .collect();
        let next: Vec<Option<usize>> = universe
            .iter()
            .map(|&s| link(self.docs[s as usize].next))
            .collect();
        let inputs = crate::activation::CalmInputs {
            dense: &dense,
            lexical: &lexical,
            speaker_named: &speaker_named,
            prev: &prev,
            next: &next,
        };
        let scores = crate::activation::score_candidates_calm(&inputs, weights)?;
        let ranked = crate::activation::rank_calm(&scores, top_k);
        Some(
            ranked
                .into_iter()
                .map(|i| {
                    let d = &self.docs[universe[i] as usize];
                    CalmHit {
                        id: d.id,
                        pos: d.pos as usize,
                        score: scores[i] as f32,
                    }
                })
                .collect(),
        )
    }

    /// Speaker names of `engrams` in their order (for the pack), from the index where it
    /// covers the engram, else parsed from the text. The index must be current.
    pub(crate) fn speakers_for(&self, engrams: &[Engram]) -> Vec<Option<Arc<str>>> {
        engrams
            .iter()
            .map(|e| match self.by_id.get(&e.id) {
                Some(&s) => {
                    let sp = self.docs[s as usize].speaker;
                    (sp != NONE).then(|| self.speakers.names[sp as usize].clone())
                }
                None => parse_speaker(&e.episode.content).map(Arc::from),
            })
            .collect()
    }

    /// Full consistency check against `engrams` (tests): every engram of the life indexed
    /// once, in order, with the postings, lengths, speakers and stream links a fresh build
    /// would have.
    #[cfg(test)]
    pub(crate) fn assert_matches_fresh_build(&self, engrams: &[Engram], life_id: Uuid) {
        let mut fresh = CalmIndex::default();
        fresh.rebuild_from(engrams, life_id);
        assert_eq!(self.live, fresh.live, "live engram count");
        assert_eq!(self.total_len, fresh.total_len, "total document length");
        let ours: Vec<&Doc> = self.docs.iter().filter(|d| d.alive).collect();
        let theirs: Vec<&Doc> = fresh.docs.iter().filter(|d| d.alive).collect();
        assert_eq!(ours.len(), theirs.len(), "indexed engram count");
        assert_eq!(self.by_id.len(), self.live, "id map size");
        for (a, b) in ours.iter().zip(&theirs) {
            assert_eq!(a.id, b.id, "write order");
            assert_eq!(a.pos, b.pos, "hippocampus position");
            assert_eq!(a.len, b.len, "document length of {}", a.id);
            assert_eq!(
                self.speaker_of(&a.id),
                fresh.speaker_of(&b.id),
                "speaker of {}",
                a.id
            );
            assert_eq!(
                self.neighbours_of(&a.id),
                fresh.neighbours_of(&b.id),
                "neighbours of {}",
                a.id
            );
            let mut ta: Vec<(&str, u32)> = a
                .terms
                .iter()
                .map(|&(t, n)| (self.term_name(t), n))
                .collect();
            let mut tb: Vec<(&str, u32)> = b
                .terms
                .iter()
                .map(|&(t, n)| (fresh.term_name(t), n))
                .collect();
            ta.sort_unstable();
            tb.sort_unstable();
            assert_eq!(ta, tb, "terms of {}", a.id);
        }
        for (term, &id) in &fresh.terms {
            let theirs: Vec<Uuid> = fresh.postings[id as usize]
                .iter()
                .map(|&(s, _)| fresh.docs[s as usize].id)
                .collect();
            let ours: Vec<Uuid> = self
                .terms
                .get(term)
                .map(|&t| {
                    self.postings[t as usize]
                        .iter()
                        .map(|&(s, _)| self.docs[s as usize].id)
                        .collect()
                })
                .unwrap_or_default();
            assert_eq!(ours, theirs, "postings of {term:?}");
        }
        for (term, &id) in &self.terms {
            if !fresh.terms.contains_key(term) {
                assert!(
                    self.postings[id as usize].is_empty(),
                    "postings of removed term {term:?}"
                );
            }
        }
        for list in &self.postings {
            assert!(
                list.windows(2).all(|w| w[0].0 < w[1].0),
                "postings out of order"
            );
            assert!(
                list.iter().all(|&(s, _)| self.docs[s as usize].alive),
                "dead posting"
            );
        }
    }

    #[cfg(test)]
    fn term_name(&self, id: u32) -> &str {
        self.terms
            .iter()
            .find(|(_, &v)| v == id)
            .map(|(k, _)| &**k)
            .unwrap_or("")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::activation::{rank_calm, score_candidates_calm, CalmInputs};
    use crate::brain::FluctlightBrain;
    use crate::types::Episode;

    fn engram(life_id: Uuid, content: &str, context: &str) -> Engram {
        Engram {
            id: Uuid::new_v4(),
            life_id,
            neurons: Vec::new(),
            ec_neurons: Vec::new(),
            dg_neurons: Vec::new(),
            separation_index: 0.0,
            episode: Episode::new(content, context, 0.5),
            salience: 0.5,
            encoded_at_tick: 0,
            encoded_at_stage: 0,
            replay_count: 0,
            is_core: false,
        }
    }

    fn f32s(v: &serde_json::Value) -> Vec<f32> {
        v.as_array()
            .unwrap()
            .iter()
            .map(|x| x.as_f64().unwrap() as f32)
            .collect()
    }

    /// `tests/fixtures/calm_reference`: turns (engrams with exact vectors) and cues with the
    /// lanes, scores and rankings the reference implementation computed.
    fn reference() -> (Vec<Engram>, SemanticField, Uuid, Vec<serde_json::Value>) {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/calm_reference/calm_reference.json");
        let fixture: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
        let life = Uuid::new_v4();
        let mut field = SemanticField::default();
        let mut engrams = Vec::new();
        for t in fixture["turns"].as_array().unwrap() {
            let e = engram(
                life,
                t["content"].as_str().unwrap(),
                t["context"].as_str().unwrap(),
            );
            field.engram_vectors.insert(e.id, f32s(&t["vector"]));
            engrams.push(e);
        }
        let cues = fixture["cues"].as_array().unwrap().clone();
        (engrams, field, life, cues)
    }

    fn built(engrams: &[Engram], life: Uuid) -> CalmIndex {
        let mut index = CalmIndex::default();
        index.sync(engrams, life);
        index
    }

    fn reference_fixture(metric: EmbeddingMetric, key: &str) {
        let (engrams, field, life, cues) = reference();
        let index = built(&engrams, life);
        assert_eq!(index.len(), 8);
        for cue in &cues {
            let text = cue["cue"].as_str().unwrap();
            let vector = f32s(&cue["vector"]);

            // Lanes: BM25 and the speaker indicator, per turn.
            let bm = index.bm25(text);
            for (i, want) in cue["bm25"].as_array().unwrap().iter().enumerate() {
                let want = want.as_f64().unwrap();
                let got = bm.get(&(i as u32)).copied().unwrap_or(0.0);
                assert!(
                    (got - want).abs() <= 1e-5 * want.abs().max(1.0),
                    "{text}: bm25 of turn {i} is {got}, reference {want}"
                );
            }
            let named = index.speakers.named_in(text);
            for (i, want) in cue["speaker_named"].as_array().unwrap().iter().enumerate() {
                let sp = index.docs[i].speaker;
                let got = sp != NONE && named[sp as usize];
                assert_eq!(got, want.as_bool().unwrap(), "{text}: speaker of turn {i}");
            }

            // Fused scores and the ranking.
            let hits = index
                .rank(
                    text,
                    &vector,
                    &field,
                    metric,
                    &CalmWeights::default(),
                    engrams.len(),
                    0,
                    64,
                )
                .unwrap();
            let ranking: Vec<usize> = hits.iter().map(|h| h.pos).collect();
            let want: Vec<usize> = cue[key]["ranking"]
                .as_array()
                .unwrap()
                .iter()
                .map(|x| x.as_u64().unwrap() as usize)
                .collect();
            assert_eq!(ranking, want, "{text} ({key})");
            let scores = cue[key]["scores"].as_array().unwrap();
            for h in &hits {
                let want = scores[h.pos].as_f64().unwrap();
                assert!(
                    (f64::from(h.score) - want).abs() < 2e-5,
                    "{text} ({key}): score of turn {} is {}, reference {want}",
                    h.pos,
                    h.score
                );
            }
        }
    }

    #[test]
    fn reference_fixture_cosine() {
        reference_fixture(EmbeddingMetric::Cosine, "cos");
    }

    #[test]
    fn reference_fixture_dot() {
        reference_fixture(EmbeddingMetric::Dot, "dot");
    }

    #[test]
    fn reference_fixture_cosine_and_dot_rank_differently() {
        // The fixture's vectors have different lengths, so the metric matters.
        let (engrams, field, life, cues) = reference();
        let index = built(&engrams, life);
        let mut differ = 0;
        for cue in &cues {
            let v = f32s(&cue["vector"]);
            let text = cue["cue"].as_str().unwrap();
            let rank = |m| {
                index
                    .rank(text, &v, &field, m, &CalmWeights::default(), 8, 0, 64)
                    .unwrap()
                    .iter()
                    .map(|h| h.pos)
                    .collect::<Vec<_>>()
            };
            if rank(EmbeddingMetric::Cosine) != rank(EmbeddingMetric::Dot) {
                differ += 1;
            }
        }
        assert!(differ >= 3, "only {differ} cues rank differently");
    }

    #[test]
    fn large_store_universe_matches_exact_when_caps_cover_everything() {
        let (engrams, field, life, cues) = reference();
        let index = built(&engrams, life);
        for cue in &cues {
            let v = f32s(&cue["vector"]);
            let text = cue["cue"].as_str().unwrap();
            let w = CalmWeights::default();
            let exact = index
                .rank(text, &v, &field, EmbeddingMetric::Cosine, &w, 8, 0, 64)
                .unwrap();
            // exact_max below the store size: the bounded universe, but with caps >= N.
            let bounded = index
                .rank(text, &v, &field, EmbeddingMetric::Cosine, &w, 8, 2, 8)
                .unwrap();
            assert_eq!(exact, bounded, "{text}");
        }
    }

    #[test]
    fn large_store_universe_is_dense_and_lexical_tops_plus_neighbours() {
        // Above `exact_max`, the scored set is the dense top-cap, the BM25 top-cap and their
        // stream neighbours, and the z-score, bm_max and min(s) are taken over that set.
        let (engrams, field, life, cues) = reference();
        let index = built(&engrams, life);
        let w = CalmWeights::default();
        let pos_of = |id: &Uuid| engrams.iter().position(|e| e.id == *id).unwrap();
        let mut bounded = 0;
        for cue in &cues {
            let v = f32s(&cue["vector"]);
            let text = cue["cue"].as_str().unwrap();
            let mut set: HashSet<usize> =
                crate::index::semantic_top_k_scored(&field, &v, 2, EmbeddingMetric::Cosine)
                    .iter()
                    .map(|(id, _)| pos_of(id))
                    .collect();
            let bm = index.bm25(text);
            let mut lex: Vec<(u32, f64)> = bm.iter().map(|(&s, &x)| (s, x)).collect();
            lex.sort_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(&b.0)));
            set.extend(lex.iter().take(2).map(|&(s, _)| s as usize));
            for p in set.clone() {
                let (prev, next) = index.neighbours_of(&engrams[p].id).unwrap();
                set.extend([prev, next].into_iter().flatten().map(|id| pos_of(&id)));
            }
            let mut universe: Vec<usize> = set.into_iter().collect();
            universe.sort_unstable();
            let at = |p: usize| universe.iter().position(|&q| q == p);
            let link = |id: Option<Uuid>| id.and_then(|id| at(pos_of(&id)));
            let dense: Vec<Option<f32>> = universe
                .iter()
                .map(|&p| {
                    let (row, n) = field.engram_vectors.get_with_norm(&engrams[p].id).unwrap();
                    similarity(EmbeddingMetric::Cosine, &v, norm(&v), row, n)
                })
                .collect();
            let lexical: Vec<f64> = universe
                .iter()
                .map(|&p| bm.get(&(p as u32)).copied().unwrap_or(0.0))
                .collect();
            let named = index.speakers.named_in(text);
            let speaker_named: Vec<bool> = universe
                .iter()
                .map(|&p| {
                    let sp = index.docs[p].speaker;
                    sp != NONE && named[sp as usize]
                })
                .collect();
            let (prev, next): (Vec<_>, Vec<_>) = universe
                .iter()
                .map(|&p| {
                    let (a, b) = index.neighbours_of(&engrams[p].id).unwrap();
                    (link(a), link(b))
                })
                .unzip();
            let scores = score_candidates_calm(
                &CalmInputs {
                    dense: &dense,
                    lexical: &lexical,
                    speaker_named: &speaker_named,
                    prev: &prev,
                    next: &next,
                },
                &w,
            )
            .unwrap();
            let want: Vec<(usize, f32)> = rank_calm(&scores, 2)
                .into_iter()
                .map(|i| (universe[i], scores[i] as f32))
                .collect();
            let hits = index
                .rank(text, &v, &field, EmbeddingMetric::Cosine, &w, 2, 2, 2)
                .unwrap();
            let got: Vec<(usize, f32)> = hits.iter().map(|h| (h.pos, h.score)).collect();
            assert_eq!(got, want, "{text}");
            bounded += usize::from(universe.len() < engrams.len());
        }
        assert!(bounded >= 2, "only {bounded} cues scored a bounded set");
    }

    // ── Edge cases of the scored set ─────────────────────────────────────────────────

    #[test]
    fn empty_index_ranks_nothing() {
        let index = built(&[], Uuid::new_v4());
        assert!(index.is_built() && index.is_empty());
        let field = SemanticField::default();
        assert!(index
            .rank(
                "anything",
                &[1.0, 0.0],
                &field,
                EmbeddingMetric::Cosine,
                &CalmWeights::default(),
                5,
                0,
                64
            )
            .is_none());
    }

    #[test]
    fn no_comparable_vector_ranks_nothing() {
        let life = Uuid::new_v4();
        let engrams = vec![engram(life, "Caroline: hello there", "s")];
        let index = built(&engrams, life);
        let mut field = SemanticField::default();
        let w = CalmWeights::default();
        // No vector at all, then a vector of another dimension.
        assert!(index
            .rank(
                "hello",
                &[1.0, 0.0],
                &field,
                EmbeddingMetric::Cosine,
                &w,
                5,
                0,
                64
            )
            .is_none());
        field
            .engram_vectors
            .insert(engrams[0].id, vec![1.0, 0.0, 0.0]);
        assert!(index
            .rank(
                "hello",
                &[1.0, 0.0],
                &field,
                EmbeddingMetric::Cosine,
                &w,
                5,
                0,
                64
            )
            .is_none());
        assert!(index
            .rank("hello", &[], &field, EmbeddingMetric::Cosine, &w, 5, 0, 64)
            .is_none());
    }

    #[test]
    fn single_engram_scores_its_lanes_only() {
        let life = Uuid::new_v4();
        let engrams = vec![engram(life, "pottery class", "s")];
        let index = built(&engrams, life);
        let mut field = SemanticField::default();
        field.engram_vectors.insert(engrams[0].id, vec![0.3, 0.4]);
        let w = CalmWeights::default();
        // One score: deviation 0, so z = 0; no lexical match, no neighbour (adds A * 0).
        let hits = index
            .rank(
                "zebra",
                &[1.0, 0.0],
                &field,
                EmbeddingMetric::Cosine,
                &w,
                5,
                0,
                64,
            )
            .unwrap();
        assert_eq!(
            hits,
            vec![CalmHit {
                id: engrams[0].id,
                pos: 0,
                score: 0.0
            }]
        );
        // A lexical match: BM25 of the single document is its idf, gated by idf / TAU.
        let idf = (1.0f64 + 0.5 / 1.5).ln();
        let base = CALM_LEXICAL_WEIGHT * (idf / CALM_LEXICAL_TAU);
        let want = base + CALM_NEIGHBOUR_WEIGHT * base;
        let hits = index
            .rank(
                "pottery",
                &[1.0, 0.0],
                &field,
                EmbeddingMetric::Cosine,
                &w,
                5,
                0,
                64,
            )
            .unwrap();
        assert_eq!(hits.len(), 1);
        assert!(
            (f64::from(hits[0].score) - want).abs() < 1e-6,
            "{hits:?} vs {want}"
        );
    }

    #[test]
    fn equal_dense_scores_keep_write_order() {
        let life = Uuid::new_v4();
        let engrams: Vec<Engram> = (0..4)
            .map(|i| engram(life, &format!("note number {i}"), &format!("s{i}")))
            .collect();
        let index = built(&engrams, life);
        let mut field = SemanticField::default();
        for e in &engrams {
            field.engram_vectors.insert(e.id, vec![0.5, 0.5]);
        }
        let hits = index
            .rank(
                "zebra",
                &[1.0, 0.0],
                &field,
                EmbeddingMetric::Cosine,
                &CalmWeights::default(),
                4,
                0,
                64,
            )
            .unwrap();
        assert_eq!(hits.iter().map(|h| h.pos).collect::<Vec<_>>(), [0, 1, 2, 3]);
        assert!(hits.iter().all(|h| h.score == 0.0));
    }

    #[test]
    fn score_rule_on_hand_made_inputs() {
        let w = CalmWeights::default();
        // Isolated engrams: z plus A * min(z).
        let s = score_candidates_calm(
            &CalmInputs {
                dense: &[Some(1.0), Some(0.0), Some(-1.0)],
                lexical: &[0.0; 3],
                speaker_named: &[false; 3],
                prev: &[None; 3],
                next: &[None; 3],
            },
            &w,
        )
        .unwrap();
        let z = 1.0 / (2.0f64 / 3.0).sqrt();
        let want = [z, 0.0, -z].map(|x| x + CALM_NEIGHBOUR_WEIGHT * -z);
        for (a, b) in s.iter().zip(want) {
            assert!((a - b).abs() < 1e-6, "{s:?} vs {want:?}");
        }

        // A missing dense score takes the lowest z; neighbours read pre-propagation scores;
        // lexical lane gated at bm_max / TAU; speaker boost.
        let s = score_candidates_calm(
            &CalmInputs {
                dense: &[Some(1.0), None, Some(0.0)],
                lexical: &[0.0, 4.0, 2.0],
                speaker_named: &[true, false, false],
                prev: &[None, Some(0), Some(1)],
                next: &[Some(1), Some(2), None],
            },
            &w,
        )
        .unwrap();
        let gate = 4.0 / CALM_LEXICAL_TAU;
        let pre = [
            1.0 + CALM_SPEAKER_WEIGHT,
            -1.0 + CALM_LEXICAL_WEIGHT * gate,
            -1.0 + CALM_LEXICAL_WEIGHT * gate * 0.5,
        ];
        let want = [
            pre[0] + CALM_NEIGHBOUR_WEIGHT * pre[1],
            pre[1] + CALM_NEIGHBOUR_WEIGHT * pre[0].max(pre[2]),
            pre[2] + CALM_NEIGHBOUR_WEIGHT * pre[1],
        ];
        for (a, b) in s.iter().zip(want) {
            assert!((a - b).abs() < 1e-9, "{s:?} vs {want:?}");
        }

        // The gate saturates at 1 once bm_max >= TAU; TAU = 0 disables it.
        for (tau, bm_max) in [(8.0, 16.0), (0.0, 0.5)] {
            let s = score_candidates_calm(
                &CalmInputs {
                    dense: &[Some(0.0), Some(0.0)],
                    lexical: &[bm_max, 0.0],
                    speaker_named: &[false; 2],
                    prev: &[None; 2],
                    next: &[None; 2],
                },
                &CalmWeights {
                    tau,
                    neighbour: 0.0,
                    ..w
                },
            )
            .unwrap();
            assert_eq!(s, vec![CALM_LEXICAL_WEIGHT, 0.0]);
        }

        // Nothing to rank without a dense score.
        assert!(score_candidates_calm(
            &CalmInputs {
                dense: &[None, None],
                lexical: &[1.0, 0.0],
                speaker_named: &[true, false],
                prev: &[None; 2],
                next: &[None; 2],
            },
            &w,
        )
        .is_none());
    }

    #[test]
    fn rank_is_stable_and_bounded() {
        assert_eq!(rank_calm(&[1.0, 2.0, 2.0, 0.0], 3), [1, 2, 0]);
        assert_eq!(rank_calm(&[1.0, 2.0, 2.0, 0.0], 10), [1, 2, 0, 3]);
        assert_eq!(rank_calm(&[0.0; 5], 2), [0, 1]);
        assert!(rank_calm(&[1.0], 0).is_empty());
        assert!(rank_calm(&[], 3).is_empty());
    }

    // ── Text ─────────────────────────────────────────────────────────────────────────

    #[test]
    fn stopwords_match_the_reference_list() {
        let words: Vec<&str> = STOPWORDS.split_whitespace().collect();
        assert_eq!(words.len(), 165);
        assert!(words.windows(2).all(|w| w[0] < w[1]), "sorted, no repeats");
        assert!(is_stopword("the") && is_stopword("aren't") && !is_stopword("pottery"));
        assert!(!is_stopword("") && !is_stopword("The"));
    }

    #[test]
    fn stemmer_matches_reference() {
        // Values computed by the reference normaliser (benchmarks/paraphrase/lexnorm.py).
        let cases = [
            ("running", "run"),
            ("painted", "paint"),
            ("agencies", "agenc"),
            ("counseling", "counsel"),
            ("happened", "happen"),
            ("melanies", "melan"),
            ("pottery", "pottery"),
            ("class", "clas"),
            ("sunrise", "sunris"),
            ("1000", "100"),
            ("relational", "rel"),
            ("organization", "organ"),
            ("hopefulness", "hop"),
            ("nervousness", "nerv"),
            ("effectiveness", "effect"),
            ("relations", "rel"),
            ("creation", "cre"),
            ("arguments", "argu"),
            ("argument", "argu"),
            ("kindness", "kind"),
            ("paintings", "paint"),
            ("studied", "stud"),
            ("studies", "stud"),
            ("makers", "mak"),
            ("maker", "mak"),
            ("quickly", "quick"),
            ("boxes", "box"),
            ("cats", "cat"),
            ("bus", "bus"),
            ("is", "is"),
            ("was", "was"),
            ("sees", "see"),
            ("ties", "tie"),
            ("fizzled", "fizzl"),
            ("fuzzy", "fuzzy"),
            ("toss", "tos"),
            ("tree", "tre"),
            ("ages", "age"),
            ("abc", "abc"),
            ("ab", "ab"),
            ("e", "e"),
            ("cafe", "caf"),
        ];
        for (word, want) in cases {
            assert_eq!(stem(word), want, "{word}");
        }
    }

    #[test]
    fn lexical_terms_match_reference() {
        // Values computed by the reference tokenizer (`toks` in the fixture generator).
        let cases: [(&str, &[&str]); 16] = [
            (
                "Caroline's dog didn't run",
                &["carolin", "dog", "didnt", "run"],
            ),
            ("The 2 cats & 10,000 dogs!", &["cat", "10", "000", "dog"]),
            (
                "Café ÜBER straße naïve İstanbul",
                &["caf", "ber", "stra", "na", "stanbul"],
            ),
            ("what is it, really?", &[]),
            ("x y z a1 b22", &["a1", "b22"]),
            ("don\u{2019}t stop", &["stop"]),
            ("\u{212a}elvin scale", &["kelvin", "scal"]),
            ("ÉCOLE Ärger", &["col", "rger"]),
            ("x\u{2019}s ok", &["ok"]),
            ("rock'n'roll", &["rocknroll"]),
            ("e-mail re-sent", &["mail", "sent"]),
            ("naïve", &["na"]),
            ("", &[]),
            ("   ", &[]),
            ("ID42 id42 Id42", &["id42", "id42", "id42"]),
            ("Is it what it is?", &[]),
        ];
        for (text, want) in cases {
            assert_eq!(lexical_terms(text), want, "{text:?}");
        }
    }

    #[test]
    fn speaker_parsing() {
        let cases: [(&str, Option<&str>); 18] = [
            ("Caroline: I went to a support group", Some("Caroline")),
            ("  Dr. Smith : hello", Some("Dr. Smith")),
            ("Mary-Jane O'Brien: hi", Some("Mary-Jane O'Brien")),
            ("José: hola", Some("José")),
            ("Note:", Some("Note")),
            ("Bot_2:\tready", Some("Bot_2")),
            ("https://example.com", None),
            ("10:30 call with Bob", None),
            ("[ctx: a] b", None),
            ("a very long sentence that goes on: tail", None),
            ("no colon here", None),
            ("line one\nSpeaker: x", None),
            ("", None),
            (":", None),
            (": hi", None),
            ("Caroline:hi", None),
            ("ratio 3:1", None),
            ("Caroline (laughing): yes", None),
        ];
        for (text, want) in cases {
            assert_eq!(parse_speaker(text), want, "{text:?}");
        }
        let long = format!("{}: x", "a".repeat(MAX_SPEAKER_CHARS + 1));
        assert_eq!(parse_speaker(&long), None);
        let longest = format!("{}: x", "a".repeat(MAX_SPEAKER_CHARS));
        assert_eq!(
            parse_speaker(&longest).map(str::len),
            Some(MAX_SPEAKER_CHARS)
        );
    }

    #[test]
    fn speaker_matching_has_regex_word_boundaries() {
        // (name, cue, re.search(r"\b" + re.escape(name.lower()) + r"\b", cue.lower())).
        let cases = [
            ("Melanie", "when is MELANIE's pottery workshop", true),
            ("Melanie", "melanies class", false),
            ("Caroline", "ask caroline_x", false),
            ("Caroline", "hi caroline", true),
            ("Caroline", "mcaroline", false),
            ("Dr. Who", "ask dr. who now", true),
            ("Dr.", "ask dr. who", false),
            ("Dr.", "dr.who", true),
            ("Jo", "jo-ann", true),
            ("Ann Marie", "ann  marie", false),
            ("Ann Marie", "ann marie?", true),
            ("O'Brien", "o'brien said", true),
            ("José", "¿josé?", true),
            ("José", "josées", false),
            ("Mary-Jane", "mary-jane", true),
            ("Mary-Jane", "mary", false),
            ("Mary", "mary-jane", true),
            ("Bob", "bob2", false),
            ("Bob", "2bob", false),
            ("Bob", "bobé", false),
            ("İlker", "i\u{307}lker", true),
            ("A", "a b", true),
        ];
        for (name, cue, want) in cases {
            let (name_l, cue_l) = (name.to_lowercase(), cue.to_lowercase());
            assert_eq!(names_speaker(&cue_l, &name_l), want, "{name:?} in {cue:?}");
            let mut sp = Speakers::default();
            let id = sp.intern(name);
            assert_eq!(sp.named_in(cue)[id as usize], want, "{name:?} in {cue:?}");
        }
        // Several names at once, sharing a first word.
        let mut sp = Speakers::default();
        let ids = [
            sp.intern("Ann"),
            sp.intern("Ann Marie"),
            sp.intern("Bob"),
            sp.intern("Ann Lee"),
        ];
        let named = sp.named_in("did ANN MARIE call bob?");
        assert_eq!(ids.map(|i| named[i as usize]), [true, true, true, false]);
        assert!(Speakers::default().named_in("anything").is_empty());
    }

    // ── Index maintenance ────────────────────────────────────────────────────────────

    fn chat(life: Uuid, n: usize) -> Vec<Engram> {
        (0..n)
            .map(|i| {
                let who = ["Caroline", "Melanie", "Jon"][i % 3];
                let ctx = format!("session_{}", i / 4);
                engram(
                    life,
                    &format!("{who}: turn {i} about pottery {} and hiking", i % 5),
                    &ctx,
                )
            })
            .collect()
    }

    #[test]
    fn neighbours_stay_inside_their_stream() {
        let life = Uuid::new_v4();
        let mut engrams = vec![
            engram(life, "a1", "a"),
            engram(life, "b1", "b"),
            engram(life, "a2", "a"),
            engram(life, "b2", "b"),
            engram(life, "a3", "a"),
        ];
        // Same context, other agent: another stream.
        let mut other = engram(life, "a-other", "a");
        other.episode.agent_id = Some("agent-2".into());
        engrams.push(other);
        let index = built(&engrams, life);
        let id = |i: usize| engrams[i].id;
        let nb = |i: usize| index.neighbours_of(&id(i)).unwrap();
        assert_eq!(nb(0), (None, Some(id(2))), "first of its stream");
        assert_eq!(nb(2), (Some(id(0)), Some(id(4))));
        assert_eq!(nb(4), (Some(id(2)), None), "last of its stream");
        assert_eq!(nb(1), (None, Some(id(3))));
        assert_eq!(nb(3), (Some(id(1)), None));
        assert_eq!(nb(5), (None, None));
    }

    #[test]
    fn no_propagation_across_streams() {
        // Turn 0 (stream a) scores far above the rest; turn 1 (stream b) right after it in
        // write order must not inherit any of it, turn 2 (stream a) must.
        let life = Uuid::new_v4();
        let engrams = vec![
            engram(life, "x", "a"),
            engram(life, "y", "b"),
            engram(life, "z", "a"),
        ];
        let index = built(&engrams, life);
        let mut field = SemanticField::default();
        for (e, v) in engrams.iter().zip([[1.0, 0.0], [0.0, 1.0], [0.0, 1.0]]) {
            field.engram_vectors.insert(e.id, v.to_vec());
        }
        let hits = index
            .rank(
                "q",
                &[1.0, 0.0],
                &field,
                EmbeddingMetric::Cosine,
                &CalmWeights::default(),
                3,
                0,
                64,
            )
            .unwrap();
        let score = |p: usize| hits.iter().find(|h| h.pos == p).unwrap().score;
        let z = std::f32::consts::SQRT_2; // dense [1, 0, 0]: z = [sqrt 2, -1/sqrt 2, -1/sqrt 2]
        let a = CALM_NEIGHBOUR_WEIGHT as f32;
        assert!((score(1) - (-z / 2.0 + a * (-z / 2.0))).abs() < 1e-5);
        assert!((score(2) - (-z / 2.0 + a * z)).abs() < 1e-5);
        assert_eq!(hits[1].pos, 2);
    }

    #[test]
    fn sync_tracks_appends_removals_and_reorders() {
        let life = Uuid::new_v4();
        let mut engrams = chat(life, 12);
        let mut index = built(&engrams[..6], life);
        index.assert_matches_fresh_build(&engrams[..6], life);

        // Appends: O(new).
        index.sync(&engrams, life);
        assert!(index.is_current(&engrams, life));
        index.assert_matches_fresh_build(&engrams, life);

        // Removals (first, middle, last) and appends in one go.
        engrams.remove(11);
        engrams.remove(5);
        engrams.remove(0);
        engrams.extend(chat(life, 3));
        assert!(!index.is_current(&engrams, life));
        index.sync(&engrams, life);
        index.assert_matches_fresh_build(&engrams, life);

        // An order no removal explains (next to a removal, so the O(1) checks see a change):
        // rebuilt. A reorder alone is caught by the brain, which checks the hits' ids.
        engrams.remove(4);
        engrams.swap(2, 7);
        index.sync(&engrams, life);
        index.assert_matches_fresh_build(&engrams, life);

        // Engrams of another life are ignored; a new life rebuilds.
        let other = Uuid::new_v4();
        engrams.insert(3, engram(other, "Caroline: elsewhere", "session_0"));
        index.sync(&engrams, life);
        index.assert_matches_fresh_build(&engrams, life);
        index.sync(&engrams, other);
        assert_eq!(index.len(), 1);
        index.assert_matches_fresh_build(&engrams, other);

        // Everything forgotten.
        index.sync(&[], other);
        assert!(index.is_empty());
        index.assert_matches_fresh_build(&[], other);
    }

    #[test]
    fn tombstones_are_compacted() {
        let life = Uuid::new_v4();
        let mut engrams = chat(life, 1500);
        let mut index = built(&engrams, life);
        engrams.truncate(400);
        index.sync(&engrams, life);
        // More than half the slots dead: rebuilt without them.
        assert_eq!(index.docs.len(), 400);
        index.assert_matches_fresh_build(&engrams, life);
    }

    #[test]
    fn content_changes_are_reindexed() {
        let life = Uuid::new_v4();
        let mut engrams = chat(life, 8);
        let mut index = built(&engrams, life);
        engrams[3].episode.content = "Gina: totally new words".into();
        index.mark_content_changed(engrams[3].id);
        assert!(!index.is_current(&engrams, life));
        index.sync(&engrams, life);
        assert_eq!(index.speaker_of(&engrams[3].id), Some("Gina"));
        index.assert_matches_fresh_build(&engrams, life);
        // A change that drops the speaker.
        engrams[4].episode.content = "no speaker now".into();
        index.mark_content_changed(engrams[4].id);
        index.sync(&engrams, life);
        assert_eq!(index.speaker_of(&engrams[4].id), None);
        index.assert_matches_fresh_build(&engrams, life);
    }

    #[test]
    fn seeded_speakers_are_kept() {
        let life = Uuid::new_v4();
        let engrams = chat(life, 4);
        let mut index = CalmIndex::default();
        let mut seeded = HashMap::new();
        seeded.insert(engrams[0].id, Some(Arc::<str>::from("Zed")));
        seeded.insert(engrams[1].id, None);
        index.seed_speakers(seeded);
        index.sync(&engrams, life);
        assert_eq!(index.speaker_of(&engrams[0].id), Some("Zed"));
        assert_eq!(index.speaker_of(&engrams[1].id), None);
        // Not seeded: parsed from the text.
        assert_eq!(index.speaker_of(&engrams[2].id), Some("Jon"));
        // Speakers stick through a rebuild.
        index.invalidate();
        index.sync(&engrams, life);
        assert_eq!(index.speaker_of(&engrams[0].id), Some("Zed"));
        assert_eq!(
            index.speakers_for(&engrams),
            vec![
                Some(Arc::from("Zed")),
                None,
                Some(Arc::from("Jon")),
                Some(Arc::from("Caroline"))
            ]
        );
    }

    #[test]
    fn rewrite_before_first_build_drops_seeded_speaker() {
        let life = Uuid::new_v4();
        let mut engrams = chat(life, 2);
        let mut index = CalmIndex::default();
        let mut seeded = HashMap::new();
        seeded.insert(engrams[0].id, Some(Arc::<str>::from("Alice")));
        index.seed_speakers(seeded);
        engrams[0].episode.content = "Bob: the plan changed".into();
        index.mark_content_changed(engrams[0].id);
        index.sync(&engrams, life);
        assert_eq!(index.speaker_of(&engrams[0].id), Some("Bob"));
    }

    // ── Through the brain ────────────────────────────────────────────────────────────

    fn vec_for(text: &str) -> Vec<f32> {
        let mut v = vec![0.0f32; 16];
        for w in text.to_lowercase().split_whitespace() {
            let mut h: u64 = 1469598103934665603;
            for b in w.bytes() {
                h = (h ^ u64::from(b)).wrapping_mul(1099511628211);
            }
            v[(h % 16) as usize] += if (h >> 32) & 1 == 0 { 1.0 } else { -0.5 };
        }
        v
    }

    fn write(brain: &mut FluctlightBrain, content: &str, context: &str) -> Uuid {
        let mut ep = Episode::new(content, context, 0.6);
        ep.semantic_vector = Some(vec_for(content));
        let report = brain.experience(ep).unwrap();
        assert!(!report.gate_rejected && !report.deduplicated, "{content}");
        assert_eq!(
            brain.hippocampus.engrams.last().unwrap().id,
            report.engram_id
        );
        report.engram_id
    }

    const TURNS: [&str; 24] = [
        "Caroline: I went to a LGBTQ support group yesterday and it was so powerful.",
        "Melanie: Wow, that's cool! What happened at the support group?",
        "Caroline: The transgender stories were inspiring. I'm thinking about counseling.",
        "Melanie: Painting is my therapy; I painted a sunrise over the lake last week.",
        "Caroline: Researching adoption agencies, it's a big step for a single parent.",
        "Melanie: My kids loved the camping trip to the mountains, we roasted marshmallows.",
        "Caroline: Café pottery class was fun, I made a bowl!",
        "Melanie: The pottery workshop is next Friday.",
        "Caroline: My grandmother gave me a necklace from Sweden.",
        "Melanie: We ran a charity race for mental health on Saturday.",
        "Caroline: I gave a talk at my old school about identity.",
        "Melanie: Our dog Luna learned to fetch the frisbee.",
        "Caroline: Reading Becoming Nicole changed how I see my journey.",
        "Melanie: I signed up for a violin course at the community center.",
        "Caroline: The pride parade downtown was colourful and loud.",
        "Melanie: My husband built a treehouse for the children.",
        "Caroline: I volunteer at the youth shelter on Tuesdays.",
        "Melanie: We visited the aquarium and saw jellyfish glowing.",
        "Caroline: Mentoring a teenager has taught me patience.",
        "Melanie: A thunderstorm cancelled our beach picnic.",
        "Caroline: I bought hiking boots for the canyon trip.",
        "Melanie: The bakery on Elm street sells amazing croissants.",
        "Caroline: Learning sign language opened up new friendships.",
        "Melanie: Our garden finally produced ripe tomatoes.",
    ];

    fn chat_brain() -> (FluctlightBrain, Vec<Uuid>) {
        let mut brain = FluctlightBrain::new();
        let ids = TURNS
            .iter()
            .enumerate()
            .map(|(i, t)| write(&mut brain, t, &format!("session_{}", i / 8)))
            .collect();
        (brain, ids)
    }

    /// CALM recall through the brain, then: the incrementally maintained index equals a fresh
    /// build, and so does the ranking.
    fn check_brain(brain: &FluctlightBrain, cue: &str) -> Vec<Uuid> {
        let v = vec_for(cue);
        let got: Vec<Uuid> = brain
            .activate_scoped(cue, Some(&v), None, 8)
            .recalls
            .iter()
            .map(|r| r.engram_id)
            .collect();
        let life = brain.life.life_id;
        let engrams = &brain.hippocampus.engrams;
        let index = brain.calm_read();
        assert!(index.is_current(engrams, life));
        index.assert_matches_fresh_build(engrams, life);
        let fresh = built(engrams, life);
        let want: Vec<Uuid> = fresh
            .rank(
                cue,
                &v,
                &brain.semantic,
                brain.embedding_metric(),
                &CalmWeights::default(),
                8,
                0,
                64,
            )
            .unwrap()
            .iter()
            .map(|h| engrams[h.pos].id)
            .collect();
        let ours: Vec<Uuid> = index
            .rank(
                cue,
                &v,
                &brain.semantic,
                brain.embedding_metric(),
                &CalmWeights::default(),
                8,
                0,
                64,
            )
            .unwrap()
            .iter()
            .map(|h| engrams[h.pos].id)
            .collect();
        assert_eq!(ours, want);
        got
    }

    #[test]
    fn brain_index_follows_every_mutation() {
        let _env = crate::test_env::lock();
        let (mut brain, ids) = chat_brain();
        let cue = "what did Melanie say about the pottery workshop";
        assert_eq!(check_brain(&brain, cue).len(), 8);

        crate::query::forget_engram(&mut brain, ids[0]);
        crate::query::forget_engram(&mut brain, ids[12]);
        crate::query::forget_engram(&mut brain, ids[23]);
        check_brain(&brain, cue);

        brain
            .reconsolidate(
                ids[3],
                Some("Gina: completely rewritten, now about a pottery workshop".into()),
                None,
                0.0,
                None,
                false,
            )
            .unwrap();
        check_brain(&brain, cue);
        assert_eq!(brain.calm_read().speaker_of(&ids[3]), Some("Gina"));

        write(
            &mut brain,
            "Melanie: mail me at mel@example.com",
            "session_3",
        );
        assert_eq!(brain.scrub_pii().unwrap().engrams_scrubbed, 1);
        check_brain(&brain, cue);

        brain.sleep().unwrap();
        check_brain(&brain, cue);
        brain.compact().unwrap();
        check_brain(&brain, cue);
        brain.delete_by_subject("session_1").unwrap();
        check_brain(&brain, cue);
        write(
            &mut brain,
            "Caroline: after all that, a pottery workshop again",
            "session_9",
        );
        check_brain(&brain, cue);
        let clone = brain.clone();
        assert_eq!(check_brain(&clone, cue), check_brain(&brain, cue));
    }

    #[test]
    fn brain_catches_an_in_place_reorder() {
        // No mutation reorders the hippocampus today, and the O(1) currency check relies on
        // that; a reorder that keeps the length, first and last engram is still caught by the
        // id check on the hits, which rebuilds the index.
        let _env = crate::test_env::lock();
        let (mut brain, _) = chat_brain();
        let cue = "pottery workshop";
        let v = vec_for(cue);
        let recall = |brain: &FluctlightBrain| -> Vec<Uuid> {
            brain
                .activate_scoped(cue, Some(&v), None, 8)
                .recalls
                .iter()
                .map(|r| r.engram_id)
                .collect()
        };
        let before = recall(&brain);
        let n = brain.hippocampus.engrams.len();
        let top = brain
            .hippocampus
            .engrams
            .iter()
            .position(|e| e.id == before[0])
            .unwrap();
        let other = if top == 1 { 2 } else { 1 };
        assert!(top != 0 && top != n - 1);
        brain.hippocampus.engrams.swap(top, other);
        brain.invalidate_activation_cache();
        let after = recall(&brain);
        let index = brain.calm_read();
        assert!(index.is_current(&brain.hippocampus.engrams, brain.life.life_id));
        index.assert_matches_fresh_build(&brain.hippocampus.engrams, brain.life.life_id);
        let hits = index
            .rank(
                cue,
                &v,
                &brain.semantic,
                EmbeddingMetric::Cosine,
                &CalmWeights::default(),
                8,
                0,
                64,
            )
            .unwrap();
        for h in &hits {
            assert_eq!(brain.hippocampus.engrams[h.pos].id, h.id);
        }
        assert_eq!(after, hits.iter().map(|h| h.id).collect::<Vec<_>>());
    }

    #[test]
    fn text_only_stores_never_build_the_index() {
        let _env = crate::test_env::lock();
        let mut brain = FluctlightBrain::new();
        for i in 0..5 {
            brain
                .experience(Episode::new(format!("Caroline: note {i}"), "s", 0.5))
                .unwrap();
        }
        let _ = brain.activate("note");
        assert!(!brain.calm_read().is_built());
        // Legacy mode: vector writes do not build it either.
        brain.set_vector_recall_mode(VectorRecallMode::Legacy);
        write(&mut brain, "Melanie: a vector now", "s");
        let _ = brain.activate_scoped("vector", Some(&vec_for("vector")), None, 3);
        assert!(!brain.calm_read().is_built());
        // Back to CALM: the first CALM recall builds it.
        brain.set_vector_recall_mode(VectorRecallMode::Calm);
        check_brain(&brain, "vector");
        assert_eq!(brain.calm_read().len(), 6);
    }

    #[test]
    fn recall_modes_and_metrics_change_rankings_only_with_a_vector() {
        let _env = crate::test_env::lock();
        let (mut brain, _) = chat_brain();
        let ids = |r: crate::types::ActivationResult| -> Vec<Uuid> {
            r.recalls.iter().map(|x| x.engram_id).collect()
        };
        let cue = "When is Melanie's pottery workshop?";
        let v = vec_for(cue);
        assert_eq!(brain.vector_recall_mode(), VectorRecallMode::Calm);
        assert_eq!(brain.embedding_metric(), EmbeddingMetric::Cosine);
        assert_eq!(brain.recall_settings(), RecallSettings::default());
        let calm = ids(brain.activate_scoped(cue, Some(&v), None, 5));
        let text = ids(brain.activate_scoped(cue, None, None, 5));

        brain.set_vector_recall_mode(VectorRecallMode::Legacy);
        let legacy = ids(brain.activate_scoped(cue, Some(&v), None, 5));
        assert_ne!(legacy, calm);
        assert_eq!(ids(brain.activate_scoped(cue, None, None, 5)), text);
        // Legacy ignores the metric.
        brain.set_embedding_metric(EmbeddingMetric::Dot);
        assert_eq!(ids(brain.activate_scoped(cue, Some(&v), None, 5)), legacy);
        brain.set_vector_recall_mode(VectorRecallMode::Calm);
        assert!(!ids(brain.activate_scoped(cue, Some(&v), None, 5)).is_empty());
        brain.set_embedding_metric(EmbeddingMetric::Cosine);
        assert_eq!(ids(brain.activate_scoped(cue, Some(&v), None, 5)), calm);
        assert_eq!(ids(brain.activate_scoped(cue, None, None, 5)), text);
        assert_eq!(
            brain.recall_settings(),
            RecallSettings {
                embedding_metric: Some(EmbeddingMetric::Cosine),
                recall_mode: Some(VectorRecallMode::Calm),
            }
        );
    }

    #[test]
    fn settings_parse_and_display() {
        for (s, want) in [
            ("calm", Some(VectorRecallMode::Calm)),
            (" LEGACY ", Some(VectorRecallMode::Legacy)),
            ("hybrid", None),
        ] {
            assert_eq!(VectorRecallMode::parse(s), want, "{s}");
        }
        assert_eq!(VectorRecallMode::Legacy.to_string(), "legacy");
        assert!("nope".parse::<VectorRecallMode>().is_err());
        for (s, want) in [
            ("cosine", Some(EmbeddingMetric::Cosine)),
            ("COS", Some(EmbeddingMetric::Cosine)),
            ("dot", Some(EmbeddingMetric::Dot)),
            ("inner_product", Some(EmbeddingMetric::Dot)),
            ("l2", None),
        ] {
            assert_eq!(EmbeddingMetric::parse(s), want, "{s}");
        }
        assert_eq!(EmbeddingMetric::Dot.to_string(), "dot");
        assert!("l2".parse::<EmbeddingMetric>().is_err());
    }
}

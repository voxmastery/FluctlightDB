//! swarm-busd: FluctlightDB Swarm Bus v2 hot-path daemon.
//!
//! In-memory message store + BM25/symbol inverted index behind one mutex, served over a
//! Unix socket with a line protocol (v1 ops P/I/R/H unchanged, v2 ops are lowercase words).
//! Every post is appended to messages.jsonl with write(2) before it is acknowledged
//! (survives a daemon crash); a background thread fdatasyncs every few ms. The Python
//! sidecar (`fluctlightdb.swarm_bus.sidecar`) tails that journal and writes each message into the real
//! FluctlightDB brain asynchronously, so the engine never sits on the hot path.
mod json;

use std::collections::{HashMap, HashSet};
use std::fs::{File, OpenOptions};
use std::io::{BufRead, BufReader, Write};
#[cfg(windows)]
use std::net::{TcpListener, TcpStream as BusStream};
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
#[cfg(unix)]
use std::os::unix::net::{UnixListener, UnixStream as BusStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const KCODES: &[u8] = b"DCLHQBS";
const KNAMES: [&str; 7] = [
    "decision", "contract", "lock", "handoff", "question", "blocker", "status",
];
const B36: &[u8] = b"0123456789abcdefghijklmnopqrstuvwxyz";
const MAX_LINE: usize = 64 << 10;
const DUMP_CAP: usize = 200;
const STR_MIN_LEN: usize = 12;
const STR_MIN_SEEN: u32 = 2;
const TOPIC_CODE_MIN_LEN: usize = 5;
const NONE: u32 = u32::MAX;

fn b36(mut n: u64) -> String {
    let mut v = Vec::new();
    loop {
        v.push(B36[(n % 36) as usize]);
        n /= 36;
        if n == 0 {
            break;
        }
    }
    v.reverse();
    String::from_utf8(v).unwrap()
}

fn un36(s: &str) -> Option<u32> {
    if s.is_empty() || s.len() > 6 {
        return None;
    }
    u32::from_str_radix(s, 36).ok()
}

/// bijective base-26 lowercase code: 0->a .. 25->z, 26->aa
fn alpha(mut n: usize) -> String {
    let mut v = Vec::new();
    loop {
        v.push(b'a' + (n % 26) as u8);
        if n < 26 {
            break;
        }
        n = n / 26 - 1;
    }
    v.reverse();
    String::from_utf8(v).unwrap()
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn iso(ms: u64) -> String {
    let secs = (ms / 1000) as i64;
    let days = secs.div_euclid(86400);
    let rem = secs.rem_euclid(86400);
    let z = days + 719468;
    let era = z.div_euclid(146097);
    let doe = z.rem_euclid(146097);
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:03}Z",
        y,
        m,
        d,
        rem / 3600,
        (rem % 3600) / 60,
        rem % 60,
        ms % 1000
    )
}

/// ISO-8601 -> epoch ms. Accepts YYYY-MM-DDTHH:MM[:SS[.fff]][Z|+HH:MM|-HH:MM]; naive = UTC.
fn parse_iso(s: &str) -> Option<u64> {
    let b = s.trim().as_bytes();
    if b.len() < 16 {
        return None;
    }
    let num = |a: usize, z: usize| -> Option<i64> {
        std::str::from_utf8(b.get(a..z)?).ok()?.parse::<i64>().ok()
    };
    let (y, mo, d) = (num(0, 4)?, num(5, 7)?, num(8, 10)?);
    if b[4] != b'-' || b[7] != b'-' || !(b[10] == b'T' || b[10] == b' ') {
        return None;
    }
    let (h, mi) = (num(11, 13)?, num(14, 16)?);
    let mut i = 16;
    let mut sec = 0i64;
    let mut ms = 0i64;
    if b.get(i) == Some(&b':') {
        sec = num(i + 1, i + 3)?;
        i += 3;
        if b.get(i) == Some(&b'.') {
            let st = i + 1;
            let mut e = st;
            while e < b.len() && b[e].is_ascii_digit() {
                e += 1;
            }
            let frac = std::str::from_utf8(&b[st..e]).ok()?;
            let mut f = format!("{:0<3}", frac);
            f.truncate(3);
            ms = f.parse().ok()?;
            i = e;
        }
    }
    let mut off = 0i64;
    match b.get(i) {
        None | Some(b'Z') | Some(b'z') => {}
        Some(sg) if *sg == b'+' || *sg == b'-' => {
            let oh = num(i + 1, i + 3)?;
            let om = if b.get(i + 3) == Some(&b':') {
                num(i + 4, i + 6)?
            } else {
                num(i + 3, i + 5).unwrap_or(0)
            };
            off = (oh * 60 + om) * if *sg == b'+' { 1 } else { -1 };
        }
        _ => return None,
    }
    let yy = if mo <= 2 { y - 1 } else { y };
    let era = yy.div_euclid(400);
    let yoe = yy.rem_euclid(400);
    let doy = (153 * (if mo > 2 { mo - 3 } else { mo + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146097 + doe - 719468;
    let t = days * 86400 + h * 3600 + mi * 60 + sec - off * 60;
    if t < 0 {
        return None;
    }
    Some(t as u64 * 1000 + ms as u64)
}

struct Msg {
    ts_ms: u64,
    ts: String,
    id: String,
    from: u32,
    to: u32, // 0 = all
    kind: u8,
    topic: u32, // 0 = none
    reff: u32,  // 0 = none, else seq
    root: u32,  // seq of thread root
    text: String,
    files: Vec<String>,
    engram: Option<String>, // only on legacy v1 journal lines
}

#[derive(Default)]
struct Intern {
    names: Vec<String>,
    codes: Vec<Option<String>>,
    by_name: HashMap<String, u32>,
    by_code: HashMap<String, u32>,
}

impl Intern {
    fn add(&mut self, name: &str, code: Option<String>) -> u32 {
        let i = self.names.len() as u32;
        self.names.push(name.to_string());
        self.by_name.insert(name.to_string(), i);
        if let Some(c) = &code {
            self.by_code.insert(c.clone(), i);
        }
        self.codes.push(code);
        i
    }
    fn find(&self, tok: &str) -> Option<u32> {
        self.by_name
            .get(tok)
            .or_else(|| self.by_code.get(tok))
            .copied()
    }
}

#[derive(Default, Clone)]
struct Known {
    agents: HashSet<u32>,
    topics: HashSet<u32>,
    strs: HashSet<u32>,
}

struct State {
    msgs: Vec<Msg>,
    agents: Intern,
    topics: Intern,
    strs: Intern,
    seen: HashMap<String, u32>,
    known: HashMap<u32, Known>,
    cursor: HashMap<u32, u32>,
    broadcast: Vec<u32>,
    direct: HashMap<u32, Vec<u32>>,
    threads: HashMap<u32, Vec<u32>>,
    post: HashMap<String, Vec<(u32, u16)>>,
    doc_len: Vec<u16>,
    total_len: u64,
    journal: File,
    /// Set after a failed journal append: the daemon then refuses every post until restarted, so
    /// in-memory sequence numbers can never diverge from what recovery replays from the journal.
    journal_failed: Option<String>,
    meta: File,
    dirty: Arc<AtomicBool>,
    started: Instant,
    rng: u64,
    replay: bool,
    acc: Vec<f32>,
    touched: Vec<u32>,
    cursor_dirty: HashSet<u32>,
    str_min_seen: u32,
}

struct ApiErr(u16, String);
type R<T> = Result<T, ApiErr>;
fn err<T>(c: u16, m: impl Into<String>) -> R<T> {
    Err(ApiErr(c, m.into()))
}

fn word_byte(c: u8) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, b'_' | b'.' | b'/' | b'-')
}

/// Maximal runs of word bytes with trailing '.' trimmed: candidate paths / symbols.
fn words(text: &str) -> Vec<(usize, usize)> {
    let b = text.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        if word_byte(b[i]) {
            let st = i;
            while i < b.len() && word_byte(b[i]) {
                i += 1;
            }
            let mut e = i;
            while e > st && b[e - 1] == b'.' {
                e -= 1;
            }
            if e > st {
                out.push((st, e));
            }
        } else {
            i += 1;
        }
    }
    out
}

fn is_symbolish(w: &str) -> bool {
    w.len() >= STR_MIN_LEN
        && w.bytes().any(|c| matches!(c, b'_' | b'.' | b'/' | b'-'))
        && w.bytes().any(|c| c.is_ascii_alphabetic())
}

fn tokenize(text: &str, out: &mut Vec<String>) {
    let lower = text.to_lowercase();
    let mut cur = String::new();
    for c in lower.chars() {
        if c.is_alphanumeric() {
            cur.push(c);
        } else if !cur.is_empty() {
            if cur.len() >= 2 {
                out.push(std::mem::take(&mut cur));
            } else {
                cur.clear();
            }
        }
    }
    if cur.len() >= 2 {
        out.push(cur);
    }
    for (s, e) in words(&lower) {
        let w = &lower[s..e];
        if w.len() >= 3 && w.bytes().any(|c| matches!(c, b'_' | b'.' | b'/' | b'-')) {
            out.push(w.to_string());
        }
    }
}

// ---------------------------------------------------------------- v1 escaping
fn q1(v: &str, out: &mut String) {
    for c in v.chars() {
        match c {
            '%' => out.push_str("%25"),
            '|' => out.push_str("%7C"),
            ';' => out.push_str("%3B"),
            '=' => out.push_str("%3D"),
            '>' => out.push_str("%3E"),
            '\n' => out.push_str("%0A"),
            '\r' => out.push_str("%0D"),
            c => out.push(c),
        }
    }
}

fn uq1(v: &str) -> String {
    if !v.contains('%') {
        return v.to_string();
    }
    let b = v.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 3 <= b.len() {
            let tri = [b[i + 1].to_ascii_uppercase(), b[i + 2].to_ascii_uppercase()];
            let rep = match &tri {
                b"25" => Some(b'%'),
                b"7C" => Some(b'|'),
                b"3B" => Some(b';'),
                b"3D" => Some(b'='),
                b"3E" => Some(b'>'),
                b"0A" => Some(b'\n'),
                b"0D" => Some(b'\r'),
                _ => None,
            };
            if let Some(r) = rep {
                out.push(r);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8(out).unwrap_or_else(|_| v.to_string())
}

struct Draft {
    from: String,
    to: String,
    kind: u8,
    topic: String,
    text: String,
    files: Vec<String>,
    reff: u32,
}

fn kind_of(code: &str) -> Option<u8> {
    if code.len() == 1 {
        let c = code.as_bytes()[0].to_ascii_uppercase();
        if let Some(p) = KCODES.iter().position(|k| *k == c) {
            return Some(p as u8);
        }
    }
    let l = code.to_lowercase();
    KNAMES.iter().position(|k| *k == l).map(|p| p as u8)
}

/// v1 frame: SRC>DST|K|TOPIC|k=v;k2=v2
fn parse_v1(line: &str) -> R<Draft> {
    let bad = || ApiErr(400, "bad frame; want SRC>DST|K|TOPIC|k=v;k2=v2".into());
    let l = line.trim();
    let gt = l.find('>').ok_or_else(bad)?;
    let src = &l[..gt];
    if src.is_empty() || src.contains(char::is_whitespace) {
        return Err(bad());
    }
    let rest = l[gt + 1..].trim_start();
    let p1 = rest.find('|').ok_or_else(bad)?;
    let dst = rest[..p1].trim_end();
    if dst.is_empty() || dst.contains(char::is_whitespace) {
        return Err(bad());
    }
    let rest = &rest[p1 + 1..];
    let p2 = rest.find('|').ok_or_else(bad)?;
    let code = rest[..p2].trim();
    if code.is_empty() || !code.bytes().all(|c| c.is_ascii_alphabetic()) {
        return Err(bad());
    }
    let rest = &rest[p2 + 1..];
    let p3 = rest.find('|').ok_or_else(bad)?;
    let topic = uq1(rest[..p3].trim());
    let kvs = rest[p3 + 1..].trim();
    let kind = kind_of(code)
        .ok_or_else(|| ApiErr(400, format!("bad kind code '{}'", code.to_uppercase())))?;
    // split only on ';' that starts a new key= pair, so raw ';' inside m= survives
    let b = kvs.as_bytes();
    let mut parts: Vec<&str> = Vec::new();
    let mut st = 0;
    let mut i = 0;
    while i < b.len() {
        if b[i] == b';' {
            let mut j = i + 1;
            while j < b.len() && b[j] == b' ' {
                j += 1;
            }
            let ks = j;
            if j < b.len() && (b[j].is_ascii_alphabetic() || b[j] == b'_') {
                while j < b.len() && (b[j].is_ascii_alphanumeric() || b[j] == b'_') {
                    j += 1;
                }
                if j > ks && j < b.len() && b[j] == b'=' {
                    parts.push(&kvs[st..i]);
                    st = i + 1;
                }
            }
        }
        i += 1;
    }
    parts.push(&kvs[st..]);
    let mut text = String::new();
    let mut files = Vec::new();
    for p in parts {
        if p.is_empty() {
            continue;
        }
        let (k, v) = match p.find('=') {
            Some(e) => (p[..e].trim(), uq1(p[e + 1..].trim())),
            None => (p.trim(), String::new()),
        };
        match k {
            "m" => text = v,
            "f" => {
                files = v
                    .split(',')
                    .filter(|f| !f.is_empty())
                    .map(|f| f.to_string())
                    .collect()
            }
            _ => {}
        }
    }
    Ok(Draft {
        from: uq1(src),
        to: uq1(dst),
        kind,
        topic: if topic == "-" { String::new() } else { topic },
        text,
        files,
        reff: 0,
    })
}

impl State {
    // ------------------------------------------------------------ interning
    fn meta_write(&mut self, line: &str) {
        if self.replay {
            return;
        }
        let _ = self.meta.write_all(line.as_bytes());
        self.dirty.store(true, Ordering::Relaxed);
    }

    fn meta_d(&mut self, ns: &str, code: &str, value: &str) {
        let mut s = String::from("{\"d\":[");
        json::esc(ns, &mut s);
        s.push(',');
        json::esc(code, &mut s);
        s.push(',');
        json::esc(value, &mut s);
        s.push_str("]}\n");
        self.meta_write(&s);
    }

    fn agent(&mut self, tok: &str) -> u32 {
        if tok == "all" || tok == "*" {
            return 0;
        }
        if let Some(i) = self.agents.find(tok) {
            return i;
        }
        let codeish =
            !tok.is_empty() && tok.len() <= 2 && tok.bytes().all(|c| c.is_ascii_lowercase());
        let code = if codeish {
            tok.to_string()
        } else {
            let mut n = 0;
            loop {
                let c = alpha(n);
                if !self.agents.by_code.contains_key(&c) && !self.agents.by_name.contains_key(&c) {
                    break c;
                }
                n += 1;
            }
        };
        let i = self.agents.add(tok, Some(code.clone()));
        self.meta_d("@", &code, tok);
        i
    }

    fn topic(&mut self, tok: &str) -> u32 {
        if tok.is_empty() || tok == "-" {
            return 0;
        }
        if let Some(i) = self.topics.find(tok) {
            return i;
        }
        let code = if tok.len() >= TOPIC_CODE_MIN_LEN {
            let mut n = 0u64;
            Some(loop {
                let c = b36(n);
                if !self.topics.by_code.contains_key(&c) && !self.topics.by_name.contains_key(&c) {
                    break c;
                }
                n += 1;
            })
        } else {
            None
        };
        let i = self.topics.add(tok, code.clone());
        if let Some(c) = code {
            self.meta_d("#", &c, tok);
        }
        i
    }

    fn learn_word(&mut self, w: &str) {
        if !is_symbolish(w) || self.strs.by_name.contains_key(w) {
            return;
        }
        if self.seen.len() > 200_000 && !self.seen.contains_key(w) {
            return;
        }
        let n = self.seen.entry(w.to_string()).or_insert(0);
        *n += 1;
        if self.str_min_seen > 0 && *n >= self.str_min_seen {
            let mut k = self.strs.names.len() as u64;
            let code = loop {
                let c = b36(k);
                if !self.strs.by_code.contains_key(&c) {
                    break c;
                }
                k += 1;
            };
            self.strs.add(w, Some(code.clone()));
            self.seen.remove(w);
            self.meta_d("$", &code, w);
        }
    }

    // ------------------------------------------------------------ store
    fn index(&mut self, m: Msg) -> u32 {
        let seq = self.msgs.len() as u32 + 1;
        let mut toks = Vec::new();
        tokenize(&m.text, &mut toks);
        for f in &m.files {
            tokenize(f, &mut toks);
        }
        tokenize(&self.agents.names[m.from as usize], &mut toks);
        if m.topic != 0 {
            tokenize(&self.topics.names[m.topic as usize], &mut toks);
        }
        let dl = toks.len().min(u16::MAX as usize) as u16;
        toks.sort_unstable();
        let mut i = 0;
        while i < toks.len() {
            let mut j = i + 1;
            while j < toks.len() && toks[j] == toks[i] {
                j += 1;
            }
            let tf = (j - i).min(u16::MAX as usize) as u16;
            self.post
                .entry(std::mem::take(&mut toks[i]))
                .or_default()
                .push((seq - 1, tf));
            i = j;
        }
        self.doc_len.push(dl);
        self.total_len += dl as u64;
        let ws: Vec<String> = words(&m.text)
            .into_iter()
            .map(|(s, e)| m.text[s..e].to_string())
            .collect();
        for w in ws {
            self.learn_word(&w);
        }
        for f in m.files.clone() {
            self.learn_word(&f);
        }
        if m.to == 0 {
            self.broadcast.push(seq);
        } else {
            self.direct.entry(m.to).or_default().push(seq);
        }
        self.threads.entry(m.root).or_default().push(seq);
        self.msgs.push(m);
        seq
    }

    fn record_json(&self, seq: u32, score: Option<f32>) -> String {
        let m = &self.msgs[seq as usize - 1];
        let mut s = String::with_capacity(160 + m.text.len());
        s.push_str("{\"seq\":");
        s.push_str(&seq.to_string());
        s.push_str(",\"id\":");
        json::esc(&m.id, &mut s);
        if let Some(e) = &m.engram {
            s.push_str(",\"engram_id\":");
            json::esc(e, &mut s);
        }
        s.push_str(",\"ts\":");
        json::esc(&m.ts, &mut s);
        s.push_str(",\"from\":");
        json::esc(&self.agents.names[m.from as usize], &mut s);
        s.push_str(",\"to\":");
        json::esc(
            if m.to == 0 {
                "all"
            } else {
                &self.agents.names[m.to as usize]
            },
            &mut s,
        );
        s.push_str(",\"topic\":");
        json::esc(
            if m.topic == 0 {
                ""
            } else {
                &self.topics.names[m.topic as usize]
            },
            &mut s,
        );
        s.push_str(",\"kind\":");
        json::esc(KNAMES[m.kind as usize], &mut s);
        s.push_str(",\"message\":");
        json::esc(&m.text, &mut s);
        s.push_str(",\"files\":[");
        for (i, f) in m.files.iter().enumerate() {
            if i > 0 {
                s.push(',');
            }
            json::esc(f, &mut s);
        }
        s.push_str("],\"ref\":");
        if m.reff == 0 {
            s.push_str("null");
        } else {
            s.push_str(&m.reff.to_string());
        }
        if let Some(sc) = score {
            s.push_str(&format!(",\"score\":{:.4}", sc));
        }
        s.push('}');
        s
    }

    fn next_id(&mut self) -> String {
        self.rng ^= self.rng << 13;
        self.rng ^= self.rng >> 7;
        self.rng ^= self.rng << 17;
        format!("{:012x}", self.rng & 0xffff_ffff_ffff)
    }

    fn default_dst(&self, from: u32, reff: u32) -> u32 {
        if reff == 0 {
            return 0;
        }
        let p = &self.msgs[reff as usize - 1];
        if p.to == 0 {
            0
        } else if p.from == from {
            p.to
        } else {
            p.from
        }
    }

    /// Every rule do_post enforces before it changes anything (used to validate converse batches up front).
    fn check_draft(&self, d: &Draft) -> R<()> {
        if let Some(e) = &self.journal_failed {
            return err(
                503,
                format!("journal write failed earlier ({}); restart swarm-busd", e),
            );
        }
        let from_s = d.from.trim();
        if from_s.is_empty() || from_s == "all" || from_s == "*" || from_s == "-" {
            return err(400, "'from' is required");
        }
        if d.text.trim().is_empty() {
            return err(400, "'message' is required");
        }
        if from_s.contains(char::is_whitespace)
            || d.to.contains(char::is_whitespace)
            || d.topic.contains(char::is_whitespace)
        {
            return err(400, "agent and topic names must not contain whitespace");
        }
        if d.reff != 0 && d.reff as usize > self.msgs.len() {
            return err(404, format!("no frame {}", b36(d.reff as u64)));
        }
        Ok(())
    }

    fn do_post(&mut self, d: Draft) -> R<u32> {
        self.check_draft(&d)?;
        let from_s = d.from.trim();
        let from = self.agent(from_s);
        let to = if d.to.is_empty() {
            self.default_dst(from, d.reff)
        } else {
            self.agent(d.to.trim())
        };
        let (topic, root) = if d.reff != 0 {
            let p = &self.msgs[d.reff as usize - 1];
            (if d.topic.is_empty() { p.topic } else { NONE }, p.root)
        } else {
            (NONE, self.msgs.len() as u32 + 1)
        };
        let topic = if topic == NONE {
            self.topic(&d.topic)
        } else {
            topic
        };
        let ts_ms = now_ms();
        let m = Msg {
            ts_ms,
            ts: iso(ts_ms),
            id: self.next_id(),
            from,
            to,
            kind: d.kind,
            topic,
            reff: d.reff,
            root,
            text: d.text.trim().to_string(),
            files: d.files,
            engram: None,
        };
        let seq = self.index(m);
        let mut line = self.record_json(seq, None);
        line.push('\n');
        let before = self.journal.metadata().map(|md| md.len()).ok();
        if let Err(e) = self.journal.write_all(line.as_bytes()) {
            // drop any partial record so it cannot swallow a later line, then stop accepting posts:
            // the message is already indexed in memory, and only a restart (journal replay) is consistent
            if let Some(n) = before {
                let _ = self.journal.set_len(n);
            }
            self.journal_failed = Some(e.to_string());
            return err(500, format!("journal write failed: {}", e));
        }
        self.dirty.store(true, Ordering::Relaxed);
        Ok(seq)
    }

    // ------------------------------------------------------------ selection
    /// Newest-first merge of broadcast + direct[agent]; stops after `limit` hits or at seq<=since.
    fn inbox_tail(&self, agent: u32, limit: usize, since: u32, include_self: bool) -> Vec<u32> {
        let empty: Vec<u32> = Vec::new();
        let a = &self.broadcast;
        let b = self.direct.get(&agent).unwrap_or(&empty);
        let (mut i, mut j) = (a.len(), b.len());
        let mut out = Vec::new();
        while out.len() < limit && (i > 0 || j > 0) {
            let s = if j == 0 || (i > 0 && a[i - 1] > b[j - 1]) {
                i -= 1;
                a[i]
            } else {
                j -= 1;
                b[j]
            };
            if s <= since {
                break;
            }
            if !include_self && self.msgs[s as usize - 1].from == agent {
                continue;
            }
            out.push(s);
        }
        out.reverse();
        out
    }

    /// Oldest-first unread after `since` (up to cap) + count of what is left.
    fn inbox_head(
        &self,
        agent: u32,
        since: u32,
        cap: usize,
        include_self: bool,
    ) -> (Vec<u32>, usize) {
        let empty: Vec<u32> = Vec::new();
        let a = &self.broadcast;
        let b = self.direct.get(&agent).unwrap_or(&empty);
        let mut i = a.partition_point(|s| *s <= since);
        let mut j = b.partition_point(|s| *s <= since);
        let mut out = Vec::new();
        let mut more = 0;
        while i < a.len() || j < b.len() {
            let s = if j >= b.len() || (i < a.len() && a[i] < b[j]) {
                i += 1;
                a[i - 1]
            } else {
                j += 1;
                b[j - 1]
            };
            if !include_self && self.msgs[s as usize - 1].from == agent {
                continue;
            }
            if out.len() < cap {
                out.push(s);
            } else {
                more += 1;
            }
        }
        (out, more)
    }

    fn recall(&mut self, query: &str, limit: usize) -> Vec<(u32, f32)> {
        let mut qt = Vec::new();
        tokenize(query, &mut qt);
        qt.sort_unstable();
        qt.dedup();
        let n = self.msgs.len() as f32;
        if n == 0.0 || qt.is_empty() {
            return Vec::new();
        }
        let avg = (self.total_len as f32 / n).max(1.0);
        // dense accumulator reused across calls (no hashing on the hot path)
        let mut acc = std::mem::take(&mut self.acc);
        let mut touched = std::mem::take(&mut self.touched);
        acc.resize(self.msgs.len(), 0.0);
        touched.clear();
        {
            let doc_len = &self.doc_len;
            let mut score = |pl: &Vec<(u32, u16)>, w: f32| {
                let idf =
                    w * 2.2 * (1.0 + (n - pl.len() as f32 + 0.5) / (pl.len() as f32 + 0.5)).ln();
                for (d, tf) in pl {
                    let tf = *tf as f32;
                    let dl = doc_len[*d as usize] as f32;
                    let a = &mut acc[*d as usize];
                    if *a == 0.0 {
                        touched.push(*d);
                    }
                    *a += idf * tf / (tf + 1.2 * (0.25 + 0.75 * dl / avg));
                }
            };
            for t in &qt {
                if let Some(pl) = self.post.get(t) {
                    score(pl, 1.0);
                } else if t.len() >= 3 {
                    for (k, pl) in self.post.iter() {
                        if k.starts_with(t.as_str()) {
                            score(pl, 0.6);
                        }
                    }
                }
            }
        }
        let mut hits: Vec<(u32, f32)> =
            touched.iter().map(|d| (*d + 1, acc[*d as usize])).collect();
        for d in &touched {
            acc[*d as usize] = 0.0;
        }
        self.acc = acc;
        self.touched = touched;
        let cmp = |a: &(u32, f32), b: &(u32, f32)| {
            b.1.partial_cmp(&a.1)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then(b.0.cmp(&a.0))
        };
        if hits.len() > limit {
            hits.select_nth_unstable_by(limit, cmp);
            hits.truncate(limit);
        }
        hits.sort_by(cmp);
        hits
    }

    // ------------------------------------------------------------ v1 rendering
    fn frame_v1(&self, seq: u32, score: Option<f32>, out: &mut String) {
        let m = &self.msgs[seq as usize - 1];
        q1(&self.agents.names[m.from as usize], out);
        out.push('>');
        q1(
            if m.to == 0 {
                "all"
            } else {
                &self.agents.names[m.to as usize]
            },
            out,
        );
        out.push('|');
        out.push(KCODES[m.kind as usize] as char);
        out.push('|');
        if m.topic == 0 {
            out.push('-');
        } else {
            q1(&self.topics.names[m.topic as usize], out);
        }
        out.push('|');
        if let Some(s) = score {
            out.push_str(&format!("s={:.3};id={};m=", s, m.id));
            q1(&m.text.replace('\n', " "), out);
        } else {
            out.push_str("m=");
            q1(&m.text, out);
            if !m.files.is_empty() {
                out.push_str(";f=");
                q1(&m.files.join(","), out);
            }
            out.push_str(&format!(";id={};n={}", m.id, seq));
        }
        out.push('\n');
    }

    // ------------------------------------------------------------ v2 rendering
    fn spans(&self, text: &str) -> Vec<(usize, usize, u32)> {
        let mut v = Vec::new();
        if self.strs.names.is_empty() {
            return v;
        }
        for (s, e) in words(text) {
            if e - s >= STR_MIN_LEN {
                if let Some(i) = self.strs.by_name.get(&text[s..e]) {
                    v.push((s, e, *i));
                }
            }
        }
        v
    }

    /// Render frames as v2 blocks (thread per block, blank line between blocks).
    fn render_v2(&mut self, reader: Option<u32>, blocks: &[Vec<u32>], out: &mut String) {
        let mut known = reader
            .and_then(|r| self.known.get(&r).cloned())
            .unwrap_or_default();
        // pass 1: usage counts for topics/strings in this response
        let mut tcount: HashMap<u32, u32> = HashMap::new();
        let mut scount: HashMap<u32, u32> = HashMap::new();
        let mut prev_topic = 0u32;
        for b in blocks {
            for s in b {
                let m = &self.msgs[*s as usize - 1];
                if m.topic != prev_topic {
                    if m.topic != 0 {
                        *tcount.entry(m.topic).or_insert(0) += 1;
                    }
                    prev_topic = m.topic;
                }
                for (_, _, i) in self.spans(&m.text) {
                    *scount.entry(i).or_insert(0) += 1;
                }
                for f in &m.files {
                    if let Some(i) = self.strs.by_name.get(f) {
                        *scount.entry(*i).or_insert(0) += 1;
                    }
                }
            }
        }
        let mut defs = String::new();
        let mut body = String::new();
        let mut prev_topic = 0u32;
        for (bi, b) in blocks.iter().enumerate() {
            if bi > 0 {
                body.push('\n');
            }
            let mut prev = 0u32;
            for s in b {
                let m = &self.msgs[*s as usize - 1];
                body.push_str(&b36(*s as u64));
                body.push(' ');
                for a in [m.from, m.to] {
                    if a != 0 && known.agents.insert(a) {
                        defs.push_str(&format!(
                            " @{}={}",
                            self.agents.codes[a as usize].as_deref().unwrap_or("?"),
                            self.agents.names[a as usize]
                        ));
                    }
                }
                body.push_str(self.agents.codes[m.from as usize].as_deref().unwrap_or("?"));
                if m.kind != 6 {
                    body.push(KCODES[m.kind as usize] as char);
                }
                if m.to != self.default_dst(m.from, m.reff) {
                    body.push('>');
                    body.push_str(if m.to == 0 {
                        "*"
                    } else {
                        self.agents.codes[m.to as usize].as_deref().unwrap_or("?")
                    });
                }
                if m.topic != prev_topic {
                    body.push_str(" #");
                    if m.topic == 0 {
                        body.push('-');
                    } else {
                        let t = m.topic;
                        let coded = self.topics.codes[t as usize].is_some()
                            && (known.topics.contains(&t)
                                || tcount.get(&t).copied().unwrap_or(0) >= 2);
                        if coded {
                            let c = self.topics.codes[t as usize].as_deref().unwrap();
                            if known.topics.insert(t) {
                                defs.push_str(&format!(
                                    " #{}={}",
                                    c, self.topics.names[t as usize]
                                ));
                            }
                            body.push_str(c);
                        } else {
                            body.push_str(&self.topics.names[t as usize]);
                        }
                    }
                    prev_topic = m.topic;
                }
                if m.reff != 0 && m.reff != prev {
                    body.push_str(" ^");
                    body.push_str(&b36(m.reff as u64));
                }
                if !m.files.is_empty() {
                    body.push_str(" +");
                    for (i, f) in m.files.iter().enumerate() {
                        if i > 0 {
                            body.push(',');
                        }
                        let mut done = false;
                        if let Some(si) = self.strs.by_name.get(f) {
                            if known.strs.contains(si) || scount.get(si).copied().unwrap_or(0) >= 2
                            {
                                let c = self.strs.codes[*si as usize].as_deref().unwrap();
                                if known.strs.insert(*si) {
                                    defs.push_str(&format!(" ${}={}", c, f));
                                }
                                body.push('$');
                                body.push_str(c);
                                done = true;
                            }
                        }
                        if !done {
                            for ch in f.chars() {
                                match ch {
                                    ' ' => body.push_str("%20"),
                                    ',' => body.push_str("%2C"),
                                    '$' => body.push_str("%24"),
                                    '%' => body.push_str("%25"),
                                    '\\' => body.push_str("%5C"),
                                    c => body.push(c),
                                }
                            }
                        }
                    }
                }
                body.push(' ');
                // text with interned strings replaced and v2 escapes applied
                let sp = self.spans(&m.text);
                let tb = m.text.as_bytes();
                if matches!(tb.first(), Some(b'#') | Some(b'^') | Some(b'+')) {
                    body.push('\\');
                }
                let mut pos = 0;
                let push_raw = |seg: &str, body: &mut String| {
                    for ch in seg.chars() {
                        match ch {
                            '\\' => body.push_str("\\\\"),
                            '\n' => body.push_str("\\n"),
                            '\r' => body.push_str("\\r"),
                            '$' => body.push_str("\\$"),
                            c => body.push(c),
                        }
                    }
                };
                for (st, en, si) in sp {
                    if known.strs.contains(&si) || scount.get(&si).copied().unwrap_or(0) >= 2 {
                        push_raw(&m.text[pos..st], &mut body);
                        let c = self.strs.codes[si as usize].as_deref().unwrap();
                        if known.strs.insert(si) {
                            defs.push_str(&format!(" ${}={}", c, &m.text[st..en]));
                        }
                        body.push('$');
                        body.push_str(c);
                        pos = en;
                    }
                }
                push_raw(&m.text[pos..], &mut body);
                body.push('\n');
                prev = *s;
            }
        }
        if !defs.is_empty() {
            out.push_str("@D");
            out.push_str(&defs);
            out.push('\n');
        }
        out.push_str(&body);
        if let Some(r) = reader {
            self.known.insert(r, known);
        }
    }

    fn blocks_by_thread(&self, seqs: &[u32]) -> Vec<Vec<u32>> {
        let mut order: Vec<u32> = Vec::new();
        let mut map: HashMap<u32, Vec<u32>> = HashMap::new();
        for s in seqs {
            let r = self.msgs[*s as usize - 1].root;
            let e = map.entry(r).or_insert_with(|| {
                order.push(r);
                Vec::new()
            });
            e.push(*s);
        }
        order.into_iter().map(|r| map.remove(&r).unwrap()).collect()
    }

    // ------------------------------------------------------------ v2 parsing
    fn expand_v2(&self, raw: &str) -> String {
        let b = raw.as_bytes();
        let mut out: Vec<u8> = Vec::with_capacity(b.len() + 16);
        let mut i = 0;
        while i < b.len() {
            match b[i] {
                b'\\' if i + 1 < b.len() => {
                    out.push(match b[i + 1] {
                        b'n' => b'\n',
                        b'r' => b'\r',
                        c => c,
                    });
                    i += 2;
                }
                b'$' => {
                    let mut j = i + 1;
                    while j < b.len() && (b[j].is_ascii_digit() || b[j].is_ascii_lowercase()) {
                        j += 1;
                    }
                    match self.strs.by_code.get(&raw[i + 1..j]) {
                        Some(si) if j > i + 1 => {
                            out.extend_from_slice(self.strs.names[*si as usize].as_bytes());
                            i = j;
                        }
                        _ => {
                            out.push(b'$');
                            i += 1;
                        }
                    }
                }
                c => {
                    out.push(c);
                    i += 1;
                }
            }
        }
        String::from_utf8(out).unwrap_or_else(|_| raw.to_string())
    }

    /// v2 post frame: K[>DST] [#TOPIC] [^REF] [+f1,f2] text
    fn parse_v2(&self, me: &str, line: &str) -> R<Draft> {
        let l = line.trim();
        let (head, mut rest) = match l.find(' ') {
            Some(p) => (&l[..p], l[p + 1..].trim_start()),
            None => (l, ""),
        };
        let hb = head.as_bytes();
        let bad = || {
            ApiErr(
                400,
                "bad v2 frame; want K[>DST] [#TOPIC] [^REF] [+files] text, K one of D C L H Q B S"
                    .into(),
            )
        };
        if hb.is_empty() || !KCODES.contains(&hb[0]) {
            return Err(bad());
        }
        let kind = KCODES.iter().position(|k| *k == hb[0]).unwrap() as u8;
        let to = if hb.len() == 1 {
            String::new()
        } else if hb[1] == b'>' && hb.len() > 2 {
            head[2..].to_string()
        } else {
            return Err(bad());
        };
        let (mut topic, mut reff, mut files) = (String::new(), 0u32, Vec::new());
        let (mut st, mut sr, mut sf) = (false, false, false);
        loop {
            let (tok, after) = match rest.find(' ') {
                Some(p) => (&rest[..p], rest[p + 1..].trim_start()),
                None => (rest, ""),
            };
            if tok.len() < 2 {
                break;
            }
            match tok.as_bytes()[0] {
                b'#' if !st => {
                    st = true;
                    topic = tok[1..].to_string();
                    if topic == "-" {
                        topic.clear();
                    }
                }
                b'^' if !sr => {
                    sr = true;
                    reff = match un36(&tok[1..]) {
                        Some(n) if n >= 1 && n as usize <= self.msgs.len() => n,
                        _ => return err(404, format!("no frame {}", tok)),
                    };
                }
                b'+' if !sf => {
                    sf = true;
                    files = tok[1..]
                        .split(',')
                        .filter(|f| !f.is_empty())
                        .map(|f| {
                            self.expand_v2(
                                &f.replace("%20", " ")
                                    .replace("%2C", ",")
                                    .replace("%24", "\\$")
                                    .replace("%5C", "\\\\")
                                    .replace("%25", "%"),
                            )
                        })
                        .collect();
                }
                _ => break,
            }
            rest = after;
        }
        if rest.is_empty() {
            return err(400, "'message' is required");
        }
        Ok(Draft {
            from: me.to_string(),
            to,
            kind,
            topic,
            text: self.expand_v2(rest),
            files,
            reff,
        })
    }

    fn reader(&mut self, tok: &str) -> Option<u32> {
        if tok == "-" || tok.is_empty() {
            None
        } else {
            match self.agent(tok) {
                0 => None,
                a => Some(a),
            }
        }
    }

    fn set_cursor(&mut self, agent: u32, seq: u32) {
        if self.cursor.get(&agent).copied().unwrap_or(0) >= seq {
            return;
        }
        self.cursor.insert(agent, seq);
        // journaled lazily by the flusher thread (every few ms): keeps a syscall off the hot path.
        // After a daemon crash an agent can therefore be re-sent the last few ms of frames.
        self.cursor_dirty.insert(agent);
        self.dirty.store(true, Ordering::Relaxed);
    }

    fn flush_cursors(&mut self) {
        if self.cursor_dirty.is_empty() {
            return;
        }
        let mut s = String::new();
        for a in std::mem::take(&mut self.cursor_dirty) {
            s.push_str("{\"u\":[");
            json::esc(&self.agents.names[a as usize], &mut s);
            s.push_str(&format!(
                ",{}]}}\n",
                self.cursor.get(&a).copied().unwrap_or(0)
            ));
        }
        self.meta_write(&s);
    }

    fn unread_v2(&mut self, me: u32, cap: usize, out: &mut String) {
        let since = self.cursor.get(&me).copied().unwrap_or(0);
        let (seqs, more) = self.inbox_head(me, since, cap, false);
        if seqs.is_empty() {
            return;
        }
        let blocks = self.blocks_by_thread(&seqs);
        self.render_v2(Some(me), &blocks, out);
        if more > 0 {
            out.push_str(&format!("@more {}\n", more));
        }
        // everything up to the last delivered frame is read; if nothing is left, skip to the tip
        let upto = if more == 0 {
            self.msgs.len() as u32
        } else {
            *seqs.last().unwrap()
        };
        self.set_cursor(me, upto);
    }

    // ------------------------------------------------------------ dispatch
    fn handle(&mut self, line: &str, extra: &[String], out: &mut String) -> R<()> {
        let line = line.trim_end_matches(['\r', '\n']);
        let t = line.trim();
        if t.is_empty() {
            out.push_str("!empty\n");
            return Ok(());
        }
        let (op, arg) = match t.find(' ') {
            Some(p) => (&t[..p], t[p + 1..].trim_start()),
            None => (t, ""),
        };
        let lim = |s: Option<&str>, d: usize, max: usize| -> usize {
            s.and_then(|x| x.parse::<usize>().ok())
                .unwrap_or(d)
                .clamp(1, max)
        };
        match op {
            // ------------------------------------------------ v2 (lowercase words)
            "post" => {
                let (me, frame) = arg.split_once(' ').ok_or_else(|| ApiErr(400, "post <me> <frame>".into()))?;
                let d = self.parse_v2(me, frame)?;
                let seq = self.do_post(d)?;
                out.push_str(&format!("ok {}\n", b36(seq as u64)));
            }
            "converse" => {
                let mut p = arg.split_whitespace();
                let me_s = p.next().ok_or_else(|| ApiErr(400, "converse <me> <n-frames> [cap]".into()))?.to_string();
                let _n = p.next();
                let cap = lim(p.next(), DUMP_CAP, 5000);
                let mut drafts = Vec::new();
                for (i, f) in extra.iter().enumerate() {
                    match self.parse_v2(&me_s, f) {
                        Ok(d) => drafts.push(d),
                        Err(ApiErr(c, m)) => return err(c, format!("frame {}: {} (nothing posted)", i + 1, m)),
                    }
                }
                let me = self.reader(&me_s).ok_or_else(|| ApiErr(400, "converse needs an agent".into()))?;
                // validate the whole batch with do_post's rules before posting any of it
                for (i, d) in drafts.iter_mut().enumerate() {
                    d.from = me_s.clone();
                    if let Err(ApiErr(c, m)) = self.check_draft(d) {
                        return err(c, format!("frame {}: {} (nothing posted)", i + 1, m));
                    }
                }
                out.push_str("ok");
                for d in drafts {
                    let seq = self.do_post(d)?;
                    out.push(' ');
                    out.push_str(&b36(seq as u64));
                }
                out.push('\n');
                self.unread_v2(me, cap, out);
            }
            "inbox" => {
                let mut p = arg.split_whitespace();
                let me_s = p.next().ok_or_else(|| ApiErr(400, "inbox <me> [cap]".into()))?.to_string();
                let cap = lim(p.next(), DUMP_CAP, 5000);
                let me = self.reader(&me_s).ok_or_else(|| ApiErr(400, "inbox needs an agent".into()))?;
                self.unread_v2(me, cap, out);
                if out.is_empty() {
                    out.push_str("-\n");
                }
            }
            "since" => {
                let mut p = arg.split_whitespace();
                let me_s = p.next().ok_or_else(|| ApiErr(400, "since <me|-> <seq> [cap]".into()))?.to_string();
                let since = p.next().and_then(un36).ok_or_else(|| ApiErr(400, "since needs a base-36 seq".into()))?;
                let cap = lim(p.next(), DUMP_CAP, 5000);
                let rd = self.reader(&me_s);
                let (seqs, more) = match rd {
                    Some(a) => self.inbox_head(a, since, cap, true),
                    None => {
                        let n = self.msgs.len() as u32;
                        let all: Vec<u32> = (since.min(n) + 1..=n).collect();
                        let more = all.len().saturating_sub(cap);
                        (all.into_iter().take(cap).collect(), more)
                    }
                };
                if seqs.is_empty() {
                    out.push_str("-\n");
                } else {
                    let blocks = self.blocks_by_thread(&seqs);
                    self.render_v2(rd, &blocks, out);
                    if more > 0 {
                        out.push_str(&format!("@more {}\n", more));
                    }
                }
            }
            "thread" => {
                let mut p = arg.split_whitespace();
                let me_s = p.next().ok_or_else(|| ApiErr(400, "thread <me|-> <seq>".into()))?.to_string();
                let s = p.next().map(|x| x.trim_start_matches('^')).and_then(un36).filter(|n| *n >= 1 && *n as usize <= self.msgs.len());
                let s = s.ok_or_else(|| ApiErr(404, "no such frame".into()))?;
                let root = self.msgs[s as usize - 1].root;
                let seqs = self.threads.get(&root).cloned().unwrap_or_default();
                let rd = self.reader(&me_s);
                self.render_v2(rd, &[seqs], out);
            }
            "show" => {
                // show <me|-> <seq> [seq...]: render specific frames, one block each
                let mut p = arg.split_whitespace();
                let me_s = p.next().ok_or_else(|| ApiErr(400, "show <me|-> <seq>...".into()))?.to_string();
                let mut blocks = Vec::new();
                for x in p {
                    match un36(x.trim_start_matches('^')).filter(|n| *n >= 1 && *n as usize <= self.msgs.len()) {
                        Some(n) => blocks.push(vec![n]),
                        None => return err(404, format!("no frame {}", x)),
                    }
                }
                if blocks.is_empty() {
                    return err(400, "show <me|-> <seq>...");
                }
                let rd = self.reader(&me_s);
                self.render_v2(rd, &blocks, out);
            }
            "recall" => {
                let mut p = arg.splitn(3, ' ');
                let me_s = p.next().unwrap_or("-").to_string();
                let limit = lim(p.next(), 8, 100);
                let query = p.next().unwrap_or("").trim();
                if query.is_empty() {
                    return err(400, "recall <me|-> <limit> <query>");
                }
                let hits = self.recall(query, limit);
                if hits.is_empty() {
                    out.push_str("-\n");
                } else {
                    let rd = self.reader(&me_s);
                    let blocks: Vec<Vec<u32>> = hits.iter().map(|(s, _)| vec![*s]).collect();
                    self.render_v2(rd, &blocks, out);
                }
            }
            "dict" => {
                let rd = self.reader(arg.split_whitespace().next().unwrap_or("-"));
                out.push_str("@D");
                let mut k = Known::default();
                for i in 1..self.agents.names.len() {
                    out.push_str(&format!(" @{}={}", self.agents.codes[i].as_deref().unwrap_or("?"), self.agents.names[i]));
                    k.agents.insert(i as u32);
                }
                for i in 1..self.topics.names.len() {
                    if let Some(c) = &self.topics.codes[i] {
                        out.push_str(&format!(" #{}={}", c, self.topics.names[i]));
                        k.topics.insert(i as u32);
                    }
                }
                for i in 0..self.strs.names.len() {
                    out.push_str(&format!(" ${}={}", self.strs.codes[i].as_deref().unwrap(), self.strs.names[i]));
                    k.strs.insert(i as u32);
                }
                out.push('\n');
                if let Some(r) = rd {
                    self.known.insert(r, k);
                }
            }
            "forget" => {
                // an agent that lost its context: drop what the daemon thinks it knows
                if let Some(r) = self.reader(arg.split_whitespace().next().unwrap_or("-")) {
                    self.known.remove(&r);
                }
                out.push_str("ok\n");
            }
            "v1since" => {
                // v1-format transcript of everything after <seq> (decimal), regardless of audience
                let mut p = arg.split_whitespace();
                let since = p.next().and_then(|x| x.parse::<u32>().ok()).unwrap_or(0);
                let cap = lim(p.next(), 1000, 100_000);
                let n = self.msgs.len() as u32;
                if since >= n {
                    out.push_str("-\n");
                }
                for s in (since.min(n) + 1..=n).take(cap) {
                    self.frame_v1(s, None, out);
                }
            }
            "json" => self.handle_json(arg, out)?,
            // ------------------------------------------------ v1 (single letters, any case)
            _ => match op.to_ascii_uppercase().as_str() {
                "P" => {
                    let seq = self.do_post(parse_v1(arg)?)?;
                    let id = self.msgs[seq as usize - 1].id.clone();
                    out.push_str(&format!("ok {} {} -\n", seq, id));
                }
                "I" => {
                    let parts: Vec<&str> = arg.split_whitespace().collect();
                    if parts.is_empty() {
                        return err(400, "I needs <agent>");
                    }
                    let limit = match parts.get(1) {
                        Some(x) => x.parse::<i64>().map_err(|_| ApiErr(400, "'limit' must be an integer".into()))?.clamp(1, 1000) as usize,
                        None => 20,
                    };
                    let include_self = matches!(parts.get(3), Some(&"self") | Some(&"1"));
                    let agent = match self.agents.find(parts[0]) {
                        Some(a) => a,
                        None => NONE,
                    };
                    let mut seqs = self.inbox_tail(agent, limit, 0, include_self);
                    if let Some(s) = parts.get(2) {
                        if *s != "-" && *s != "0" {
                            match s.parse::<u32>() {
                                Ok(n) => seqs.retain(|x| *x > n),
                                Err(_) => {
                                    let t = parse_iso(s).ok_or_else(|| ApiErr(400, "'since' must be a seq or ISO-8601 timestamp".into()))?;
                                    seqs.retain(|x| self.msgs[*x as usize - 1].ts_ms > t);
                                }
                            }
                        }
                    }
                    if seqs.is_empty() {
                        out.push_str("-\n");
                    }
                    for s in seqs {
                        self.frame_v1(s, None, out);
                    }
                }
                "R" => {
                    let (l, q) = match arg.split_once(' ') {
                        Some((a, b)) => (a, b),
                        None => (arg, ""),
                    };
                    let (limit, query) = match l.parse::<i64>() {
                        Ok(n) => (n.clamp(1, 100) as usize, q.trim()),
                        Err(_) => (8, arg.trim()),
                    };
                    if query.is_empty() {
                        return err(400, "'query' is required");
                    }
                    let hits = self.recall(query, limit);
                    if hits.is_empty() {
                        out.push_str("-\n");
                    }
                    for (s, sc) in hits {
                        self.frame_v1(s, Some(sc), out);
                    }
                }
                "H" => out.push_str(&format!("ok mem={} pid={} up={:.1} v=2\n", self.msgs.len(), std::process::id(), self.started.elapsed().as_secs_f64())),
                _ => return err(400, format!("unknown op '{}' (v1: P/I/R/H; v2: post inbox since thread show recall converse dict)", op)),
            },
        }
        Ok(())
    }

    /// Structured (JSON-lines) access for the HTTP sidecar, the Python client and tests.
    fn handle_json(&mut self, arg: &str, out: &mut String) -> R<()> {
        let (sub, rest) = match arg.split_once(' ') {
            Some((a, b)) => (a, b.trim()),
            None => (arg, ""),
        };
        match sub {
            "inbox" => {
                // json inbox <agent> <limit> <since-seq|iso|-> <self 0|1> <topic|->
                let p: Vec<&str> = rest.split_whitespace().collect();
                if p.is_empty() {
                    return err(400, "'for' query parameter is required");
                }
                let agent = self.agents.find(p[0]).unwrap_or(NONE);
                let limit = p
                    .get(1)
                    .and_then(|x| x.parse::<usize>().ok())
                    .unwrap_or(20)
                    .clamp(1, 1000);
                let (mut since_seq, mut since_ts) = (0u32, 0u64);
                if let Some(s) = p.get(2) {
                    if *s != "-" {
                        match s.parse::<u32>() {
                            Ok(n) => since_seq = n,
                            Err(_) => {
                                since_ts = parse_iso(s).ok_or_else(|| {
                                    ApiErr(400, "'since' must be an ISO-8601 timestamp".into())
                                })?
                            }
                        }
                    }
                }
                let include_self = p.get(3) == Some(&"1");
                let topic = match p.get(4) {
                    Some(t) if *t != "-" => Some(self.topics.find(t).unwrap_or(NONE)),
                    _ => None,
                };
                let (all, _) = self.inbox_head(agent, since_seq, usize::MAX, include_self);
                let sel: Vec<u32> = all
                    .into_iter()
                    .filter(|s| {
                        let m = &self.msgs[*s as usize - 1];
                        topic.is_none_or(|t| m.topic == t) && m.ts_ms > since_ts
                    })
                    .collect();
                out.push_str(&format!("{{\"total_matching\":{}}}\n", sel.len()));
                for s in &sel[sel.len().saturating_sub(limit)..] {
                    out.push_str(&self.record_json(*s, None));
                    out.push('\n');
                }
            }
            "recall" => {
                let (l, q) = rest.split_once(' ').unwrap_or((rest, ""));
                let limit = l.parse::<usize>().unwrap_or(8).clamp(1, 100);
                if q.trim().is_empty() {
                    return err(400, "'query' is required");
                }
                for (s, sc) in self.recall(q.trim(), limit) {
                    out.push_str(&self.record_json(s, Some(sc)));
                    out.push('\n');
                }
            }
            "since" | "thread" => {
                let p: Vec<&str> = rest.split_whitespace().collect();
                let n = p.first().and_then(|x| x.parse::<u32>().ok()).unwrap_or(0);
                let seqs: Vec<u32> = if sub == "since" {
                    let limit = p
                        .get(1)
                        .and_then(|x| x.parse::<usize>().ok())
                        .unwrap_or(1000);
                    (n.min(self.msgs.len() as u32) + 1..=self.msgs.len() as u32)
                        .take(limit)
                        .collect()
                } else {
                    if n < 1 || n as usize > self.msgs.len() {
                        return err(404, "no such frame");
                    }
                    self.threads
                        .get(&self.msgs[n as usize - 1].root)
                        .cloned()
                        .unwrap_or_default()
                };
                for s in seqs {
                    out.push_str(&self.record_json(s, None));
                    out.push('\n');
                }
            }
            "status" => {
                let mut sent: Vec<(u32, Option<u32>)> = vec![(0, None); self.agents.names.len()];
                let mut kinds = [0u32; 7];
                for (i, m) in self.msgs.iter().enumerate() {
                    sent[m.from as usize].0 += 1;
                    sent[m.from as usize].1 = Some(i as u32 + 1);
                    kinds[m.kind as usize] += 1;
                }
                out.push_str("{\"agents\":[");
                let mut order: Vec<usize> = (1..self.agents.names.len())
                    .filter(|i| sent[*i].0 > 0)
                    .collect();
                order.sort_by(|a, b| self.agents.names[*a].cmp(&self.agents.names[*b]));
                for (k, i) in order.iter().enumerate() {
                    if k > 0 {
                        out.push(',');
                    }
                    out.push_str("{\"agent\":");
                    json::esc(&self.agents.names[*i], out);
                    out.push_str(&format!(",\"sent\":{},\"last_seen\":", sent[*i].0));
                    json::esc(&self.msgs[sent[*i].1.unwrap() as usize - 1].ts, out);
                    out.push_str(&format!(
                        ",\"code\":\"{}\",\"cursor\":{}}}",
                        self.agents.codes[*i].as_deref().unwrap_or(""),
                        self.cursor.get(&(*i as u32)).copied().unwrap_or(0)
                    ));
                }
                out.push_str(&format!(
                    "],\"total_messages\":{},\"messages_by_kind\":{{",
                    self.msgs.len()
                ));
                let mut first = true;
                for (i, k) in kinds.iter().enumerate() {
                    if *k > 0 {
                        if !first {
                            out.push(',');
                        }
                        first = false;
                        out.push_str(&format!("\"{}\":{}", KNAMES[i], k));
                    }
                }
                out.push_str(&format!(
                    "}},\"dict\":{{\"agents\":{},\"topics\":{},\"strings\":{}}},\"index_terms\":{},\"uptime_s\":{:.3},\"pid\":{},\"recent_events\":[",
                    self.agents.names.len() - 1,
                    self.topics.codes.iter().filter(|c| c.is_some()).count(),
                    self.strs.names.len(),
                    self.post.len(),
                    self.started.elapsed().as_secs_f64(),
                    std::process::id()
                ));
                let n = self.msgs.len();
                for (k, s) in (n.saturating_sub(10) + 1..=n).enumerate() {
                    if k > 0 {
                        out.push(',');
                    }
                    out.push_str(&self.record_json(s as u32, None));
                }
                out.push_str("]}\n");
            }
            _ => return err(400, "json inbox|recall|since|thread|status"),
        }
        Ok(())
    }
}

// -------------------------------------------------------------------- startup
fn load(root: &str, dirty: Arc<AtomicBool>) -> State {
    let jpath = format!("{}/messages.jsonl", root);
    let mpath = format!("{}/bus.meta.jsonl", root);
    let jtext = std::fs::read(&jpath).unwrap_or_default();
    let mtext = std::fs::read_to_string(&mpath).unwrap_or_default();
    let open = |p: &str| {
        OpenOptions::new()
            .create(true)
            .append(true)
            .open(p)
            .expect("open journal")
    };
    let mut agents = Intern::default();
    agents.add("all", Some("*".into()));
    let mut topics = Intern::default();
    topics.add("", Some("-".into()));
    let seed = now_ms() ^ ((std::process::id() as u64) << 32) ^ 0x9E37_79B9_7F4A_7C15;
    let mut st = State {
        msgs: Vec::new(),
        agents,
        topics,
        strs: Intern::default(),
        seen: HashMap::new(),
        known: HashMap::new(),
        cursor: HashMap::new(),
        broadcast: Vec::new(),
        direct: HashMap::new(),
        threads: HashMap::new(),
        post: HashMap::new(),
        doc_len: Vec::new(),
        total_len: 0,
        journal: open(&jpath),
        meta: open(&mpath),
        dirty,
        started: Instant::now(),
        rng: seed | 1,
        replay: true,
        acc: Vec::new(),
        touched: Vec::new(),
        cursor_dirty: HashSet::new(),
        journal_failed: None,
        str_min_seen: std::env::var("SWARM_DICT_MIN_SEEN")
            .ok()
            .and_then(|x| x.parse().ok())
            .unwrap_or(STR_MIN_SEEN),
    };
    // 1) dictionary + cursors (stable codes across restarts)
    let mut cursors: Vec<(String, u32)> = Vec::new();
    for line in mtext.lines() {
        let Some(j) = json::parse(line) else { continue };
        if let Some(d) = j.get("d").and_then(|d| d.arr()) {
            if let (Some(ns), Some(code), Some(val)) = (
                d.first().and_then(|x| x.str()),
                d.get(1).and_then(|x| x.str()),
                d.get(2).and_then(|x| x.str()),
            ) {
                match ns {
                    "@" if st.agents.find(val).is_none() => {
                        st.agents.add(val, Some(code.to_string()));
                    }
                    "#" if st.topics.find(val).is_none() => {
                        st.topics.add(val, Some(code.to_string()));
                    }
                    "$" if !st.strs.by_name.contains_key(val) => {
                        st.strs.add(val, Some(code.to_string()));
                    }
                    _ => {}
                }
            }
        } else if let Some(u) = j.get("u").and_then(|u| u.arr()) {
            if let (Some(a), Some(n)) = (
                u.first().and_then(|x| x.str()),
                u.get(1).and_then(|x| x.num()),
            ) {
                cursors.push((a.to_string(), n as u32));
            }
        }
    }
    // 2) messages; a torn last line (crash mid-write) is dropped and truncated away
    let mut good = 0usize;
    let mut pos = 0usize;
    let mut late_defs: Vec<String> = Vec::new(); // kept for diagnostics
    while pos < jtext.len() {
        let Some(nl) = jtext[pos..].iter().position(|c| *c == b'\n') else {
            break;
        };
        let line = &jtext[pos..pos + nl];
        pos += nl + 1;
        let rec = std::str::from_utf8(line).ok().and_then(json::parse);
        let Some(j) = rec else {
            if !line.iter().all(|c| c.is_ascii_whitespace()) {
                eprintln!(
                    "swarm-busd: skipping unparsable journal line at byte {}",
                    pos - nl - 1
                );
            }
            good = pos;
            continue;
        };
        let gs = |k: &str| j.get(k).and_then(|x| x.str()).unwrap_or("").to_string();
        let (na, nt, ns) = (
            st.agents.names.len(),
            st.topics.names.len(),
            st.strs.names.len(),
        );
        st.replay = true;
        let from = st.agent(&gs("from"));
        let to = st.agent(&gs("to"));
        let topic = st.topic(&gs("topic"));
        let seq = st.msgs.len() as u32 + 1;
        let reff = j
            .get("ref")
            .and_then(|x| x.num())
            .map(|n| n as u32)
            .filter(|n| *n >= 1 && *n < seq)
            .unwrap_or(0);
        let root = if reff != 0 {
            st.msgs[reff as usize - 1].root
        } else {
            seq
        };
        let ts = gs("ts");
        let kind = kind_of(&gs("kind")).unwrap_or(6);
        let files = j
            .get("files")
            .and_then(|f| f.arr())
            .map(|a| {
                a.iter()
                    .filter_map(|x| x.str().map(|s| s.to_string()))
                    .collect()
            })
            .unwrap_or_default();
        let m = Msg {
            ts_ms: parse_iso(&ts).unwrap_or(0),
            ts,
            id: gs("id"),
            from,
            to,
            kind,
            topic,
            reff,
            root,
            text: gs("message"),
            files,
            engram: j
                .get("engram_id")
                .and_then(|x| x.str())
                .map(|s| s.to_string()),
        };
        st.index(m);
        // anything interned during replay that bus.meta.jsonl did not have (legacy v1 journal,
        // or a crash between the two appends) is written back so codes stay stable
        for i in na..st.agents.names.len() {
            late_defs.push(format!(
                "@\t{}\t{}",
                st.agents.codes[i].clone().unwrap(),
                st.agents.names[i]
            ));
        }
        for i in nt..st.topics.names.len() {
            if let Some(c) = &st.topics.codes[i] {
                late_defs.push(format!("#\t{}\t{}", c, st.topics.names[i]));
            }
        }
        for i in ns..st.strs.names.len() {
            late_defs.push(format!(
                "$\t{}\t{}",
                st.strs.codes[i].clone().unwrap(),
                st.strs.names[i]
            ));
        }
        good = pos;
    }
    if good < jtext.len() {
        eprintln!(
            "swarm-busd: truncating torn journal tail ({} bytes)",
            jtext.len() - good
        );
        if let Ok(f) = OpenOptions::new().write(true).open(&jpath) {
            let _ = f.set_len(good as u64);
            let _ = f.sync_all();
        }
    }
    for (a, n) in cursors {
        if let Some(i) = st.agents.find(&a) {
            let n = n.min(st.msgs.len() as u32);
            let e = st.cursor.entry(i).or_insert(0);
            *e = (*e).max(n);
        }
    }
    st.replay = false;
    let _ = late_defs;
    // compact bus.meta.jsonl: full dictionary + one cursor line per agent, atomically replaced
    let mut meta = String::new();
    let mut d = |ns: &str, code: &str, val: &str| {
        meta.push_str("{\"d\":[");
        json::esc(ns, &mut meta);
        meta.push(',');
        json::esc(code, &mut meta);
        meta.push(',');
        json::esc(val, &mut meta);
        meta.push_str("]}\n");
    };
    for i in 1..st.agents.names.len() {
        d(
            "@",
            st.agents.codes[i].as_deref().unwrap_or(""),
            &st.agents.names[i],
        );
    }
    for i in 1..st.topics.names.len() {
        if let Some(c) = &st.topics.codes[i] {
            d("#", c, &st.topics.names[i]);
        }
    }
    for i in 0..st.strs.names.len() {
        d(
            "$",
            st.strs.codes[i].as_deref().unwrap_or(""),
            &st.strs.names[i],
        );
    }
    for (a, n) in st.cursor.iter() {
        meta.push_str("{\"u\":[");
        json::esc(&st.agents.names[*a as usize], &mut meta);
        meta.push_str(&format!(",{}]}}\n", n));
    }
    let tmp = format!("{}.tmp", mpath);
    if std::fs::write(&tmp, meta.as_bytes()).is_ok() && std::fs::rename(&tmp, &mpath).is_ok() {
        st.meta = open(&mpath);
        let _ = st.meta.sync_all();
    }
    st
}

fn serve(stream: BusStream, state: Arc<Mutex<State>>) {
    #[cfg(windows)]
    let _ = stream.set_nodelay(true); // small request/answer lines: send at once
    let mut w = match stream.try_clone() {
        Ok(w) => w,
        Err(_) => return,
    };
    let mut r = BufReader::with_capacity(16 << 10, stream);
    let mut line = String::new();
    let mut out = String::with_capacity(4096);
    loop {
        line.clear();
        match r.read_line(&mut line) {
            Ok(0) | Err(_) => return,
            Ok(n) if n > MAX_LINE => {
                let _ = w.write_all(b"!413 line too long\n.\n");
                return;
            }
            Ok(_) => {}
        }
        let mut extra: Vec<String> = Vec::new();
        if line.starts_with("converse ") {
            let n = line
                .split_whitespace()
                .nth(2)
                .and_then(|x| x.parse::<usize>().ok())
                .unwrap_or(0)
                .min(10_000);
            for _ in 0..n {
                let mut l = String::new();
                match r.read_line(&mut l) {
                    Ok(0) | Err(_) => return,
                    Ok(_) => extra.push(l.trim_end_matches(['\r', '\n']).to_string()),
                }
            }
        }
        out.clear();
        {
            let mut st = state.lock().unwrap_or_else(|e| e.into_inner());
            if let Err(ApiErr(c, m)) = st.handle(&line, &extra, &mut out) {
                out.clear();
                out.push_str(&format!("!{} {}\n", c, m.replace('\n', " ")));
            }
        }
        out.push_str(".\n");
        if w.write_all(out.as_bytes()).is_err() {
            return;
        }
    }
}

/// Default bus directory: `$SWARM_ROOT`, else `<system temp dir>/fluctlight-swarm`.
fn default_root() -> String {
    std::env::temp_dir()
        .join("fluctlight-swarm")
        .to_string_lossy()
        .into_owned()
}

static TERM: AtomicBool = AtomicBool::new(false);

extern "C" fn on_term(_sig: i32) {
    TERM.store(true, Ordering::SeqCst);
}

extern "C" {
    fn signal(signum: i32, handler: extern "C" fn(i32)) -> usize;
    #[cfg(unix)]
    fn flock(fd: i32, operation: i32) -> i32;
}

fn open_lock_file(root: &str) -> (String, OpenOptions) {
    if let Err(e) = std::fs::create_dir_all(root) {
        eprintln!("swarm-busd: cannot create {}: {}", root, e);
        std::process::exit(1);
    }
    let path = format!("{}/busd.lock", root);
    let mut o = OpenOptions::new();
    o.create(true).truncate(false).write(true);
    (path, o)
}

fn lock_taken(root: &str, path: &str) -> ! {
    eprintln!(
        "swarm-busd: another swarm-busd already owns {} (lock {}); not starting",
        root, path
    );
    std::process::exit(3);
}

/// Exclusive, non-blocking lock on <root>/busd.lock, held for the life of the process, so a second
/// daemon can never take over the socket or append to the same journal.
#[cfg(unix)]
fn lock_root(root: &str) -> File {
    const LOCK_EX: i32 = 2;
    const LOCK_NB: i32 = 4;
    use std::os::unix::io::AsRawFd;
    let (path, o) = open_lock_file(root);
    let f = match o.open(&path) {
        Ok(f) => f,
        Err(e) => {
            eprintln!("swarm-busd: cannot open {}: {}", path, e);
            std::process::exit(1);
        }
    };
    // SAFETY: flock on a valid, owned file descriptor; no memory is shared with the callee.
    if unsafe { flock(f.as_raw_fd(), LOCK_EX | LOCK_NB) } != 0 {
        lock_taken(root, &path);
    }
    f
}

/// Windows: opening busd.lock with no sharing allowed is the exclusive lock; a second daemon's
/// open fails with a sharing violation until this process exits.
#[cfg(windows)]
fn lock_root(root: &str) -> File {
    use std::os::windows::fs::OpenOptionsExt;
    let (path, mut o) = open_lock_file(root);
    o.share_mode(0);
    match o.open(&path) {
        Ok(f) => f,
        Err(e) if e.raw_os_error() == Some(32) => lock_taken(root, &path),
        Err(e) => {
            eprintln!("swarm-busd: cannot open {}: {}", path, e);
            std::process::exit(1);
        }
    }
}

/// Listen for agents. Unix: the bus.sock socket file, private to this user (0600).
#[cfg(unix)]
fn listen(sock: &str) -> (UnixListener, String) {
    let _ = std::fs::remove_file(sock);
    let listener = UnixListener::bind(sock).expect("bind bus.sock");
    let _ = std::fs::set_permissions(sock, std::fs::Permissions::from_mode(0o600));
    (listener, format!("unix:{}", sock))
}

/// Windows has no Unix sockets in Rust std: listen on 127.0.0.1 only (never the network) at
/// $SWARM_BUS_PORT (default 0 = any free port), then write "127.0.0.1:<port>" into the bus.sock
/// file, so every client finds the daemon the same way it finds the socket on Linux.
#[cfg(windows)]
fn listen(sock: &str) -> (TcpListener, String) {
    let port: u16 = std::env::var("SWARM_BUS_PORT")
        .ok()
        .and_then(|x| x.parse().ok())
        .unwrap_or(0);
    let listener = TcpListener::bind(("127.0.0.1", port)).expect("bind 127.0.0.1");
    let addr = listener.local_addr().expect("local addr").to_string();
    let tmp = format!("{}.tmp", sock);
    let _ = std::fs::remove_file(sock);
    if std::fs::write(&tmp, addr.as_bytes())
        .and_then(|_| std::fs::rename(&tmp, sock))
        .is_err()
    {
        eprintln!("swarm-busd: cannot write {}", sock);
        std::process::exit(1);
    }
    (listener, format!("tcp:{} (address in {})", addr, sock))
}

/// A stop request from swarm-bus-stop.ps1: Windows cannot send SIGTERM to a background process,
/// so the stop script creates <root>/busd.stop and the flusher shuts down cleanly on its next tick.
/// Honored on every platform (SIGTERM stays the primary signal on Linux/macOS), so the same clean
/// stop-file path can be tested by Linux CI.
fn stop_requested(root: &str) -> bool {
    std::path::Path::new(&format!("{}/busd.stop", root)).exists()
}

pub fn main() {
    // SIGTERM/SIGINT: the flusher thread notices within one tick, journals cursors, fsyncs, exits
    unsafe {
        signal(15, on_term);
        signal(2, on_term);
    }
    #[cfg(windows)]
    unsafe {
        signal(21, on_term); // SIGBREAK: Ctrl+Break, or the console window closing
    }
    let root = std::env::var("SWARM_ROOT").unwrap_or_else(|_| default_root());
    let sock = std::env::var("SWARM_BUS_SOCK").unwrap_or_else(|_| format!("{}/bus.sock", root));
    let _root_lock = lock_root(&root);
    let _ = std::fs::remove_file(format!("{}/busd.stop", root));
    let fsync_ms: u64 = std::env::var("SWARM_FSYNC_MS")
        .ok()
        .and_then(|x| x.parse().ok())
        .unwrap_or(5);
    let dirty = Arc::new(AtomicBool::new(false));
    let t0 = Instant::now();
    let st = load(&root, dirty.clone());
    // listen only once the journal is loaded, so bus.sock appears when the daemon is ready
    // (and is not left behind if loading fails)
    let (listener, listening) = listen(&sock);
    let (jf, mf) = (
        st.journal.try_clone().expect("clone"),
        st.meta.try_clone().expect("clone"),
    );
    eprintln!(
        "{} swarm-busd v2 pid={} loaded {} messages, {} agents, {} interned strings in {:.1} ms; listening on {} (fsync every {} ms)",
        iso(now_ms()),
        std::process::id(),
        st.msgs.len(),
        st.agents.names.len() - 1,
        st.strs.names.len(),
        t0.elapsed().as_secs_f64() * 1e3,
        listening,
        fsync_ms
    );
    let state = Arc::new(Mutex::new(st));
    let fstate = state.clone();
    let sock_path = sock.clone();
    let stop_root = root.clone();
    std::thread::spawn(move || loop {
        std::thread::sleep(Duration::from_millis(fsync_ms.max(1)));
        let term = TERM.load(Ordering::SeqCst) || stop_requested(&stop_root);
        if dirty.swap(false, Ordering::Relaxed) || term {
            let mut st = fstate.lock().unwrap_or_else(|e| e.into_inner());
            st.flush_cursors();
            let _ = jf.sync_data();
            let _ = mf.sync_data();
            if term {
                // still holding the lock: no request can be acknowledged after the final sync
                let _ = std::fs::remove_file(&sock_path);
                let _ = std::fs::remove_file(format!("{}/busd.stop", stop_root));
                eprintln!(
                    "{} swarm-busd pid={} clean shutdown at {} messages",
                    iso(now_ms()),
                    std::process::id(),
                    st.msgs.len()
                );
                std::process::exit(0);
            }
        }
    });
    for conn in listener.incoming() {
        match conn {
            Ok(s) => {
                let st = state.clone();
                let _ = std::thread::Builder::new()
                    .stack_size(256 << 10)
                    .spawn(move || serve(s, st));
            }
            Err(e) => eprintln!("accept: {}", e),
        }
    }
}

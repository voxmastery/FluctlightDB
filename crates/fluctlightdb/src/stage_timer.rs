//! Opt-in per-stage wall-clock timers for the recall path (diagnostics only).
//!
//! Enabled with `FLUCTLIGHT_STAGE_TIMERS=1` (read once per process). When disabled every
//! call is a single relaxed atomic-free branch on a cached bool. Timings for the most
//! recent recall on the current thread are drained with [`take`]; each recall clears the
//! buffer first ([`reset`]), so memory stays bounded when nothing drains it.

use std::cell::RefCell;
use std::sync::OnceLock;
use std::time::Instant;

fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        std::env::var("FLUCTLIGHT_STAGE_TIMERS")
            .map(|v| matches!(v.to_lowercase().as_str(), "1" | "true" | "yes" | "on"))
            .unwrap_or(false)
    })
}

thread_local! {
    static STAGES: RefCell<Vec<(&'static str, u64)>> = const { RefCell::new(Vec::new()) };
}

/// A running stopwatch; `None` when timers are disabled.
pub struct Lap(Option<Instant>);

pub fn start() -> Lap {
    Lap(if enabled() {
        Some(Instant::now())
    } else {
        None
    })
}

impl Lap {
    /// Record time since the last lap under `name`, then restart.
    pub fn lap(&mut self, name: &'static str) {
        if let Some(t0) = self.0 {
            let now = Instant::now();
            let ns = now.duration_since(t0).as_nanos() as u64;
            STAGES.with(|s| s.borrow_mut().push((name, ns)));
            self.0 = Some(now);
        }
    }
}

/// Add a pre-measured duration (ns) under `name`.
pub fn record(name: &'static str, ns: u64) {
    if enabled() {
        STAGES.with(|s| s.borrow_mut().push((name, ns)));
    }
}

pub fn is_enabled() -> bool {
    enabled()
}

/// Clear this thread's buffer. Called at the start of every recall so the buffer only
/// ever holds one recall's stages, even when nobody drains it with [`take`].
pub fn reset() {
    if enabled() {
        STAGES.with(|s| s.borrow_mut().clear());
    }
}

/// Drain the timings recorded on this thread (summing repeated names).
pub fn take() -> Vec<(&'static str, u64)> {
    STAGES.with(|s| {
        let mut out: Vec<(&'static str, u64)> = Vec::new();
        for (k, v) in s.borrow_mut().drain(..) {
            if let Some(e) = out.iter_mut().find(|(n, _)| *n == k) {
                e.1 += v;
            } else {
                out.push((k, v));
            }
        }
        out
    })
}

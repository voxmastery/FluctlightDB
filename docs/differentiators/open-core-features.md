# Open-core features: where the code lives

Source pointers for three features that ship in the MIT OR Apache-2.0 crate
(`crates/fluctlightdb`) and run in-process, with no model or network call.
Line ranges were read from the tree at commit `f8ef9d60` (version 0.5.22). If the
code moves, these ranges go stale; re-check with `grep -n` on the named functions.

Measured evidence that write and recall make no network call is in
`benchmarks/results/d1_d2_2026-12-11.json` (D1 section), produced by
`benchmarks/differentiators/d1_zero_dependency.py`.

## 1. Association graph (synapses between neurons)

| What | Where |
|---|---|
| Graph struct (adjacency + synapse store) | `crates/fluctlightdb/src/graph.rs:12-46` |
| `impl BrainGraph` begins (`register_neuron`) | `crates/fluctlightdb/src/graph.rs:73-76` |
| `add_synapse` (capped insert) | `crates/fluctlightdb/src/graph.rs:79-138` |
| `neighbors` (outgoing edges used by spreading activation) | `crates/fluctlightdb/src/graph.rs:185-202` |
| `co_activate` (Hebbian strengthening of co-active neurons) | `crates/fluctlightdb/src/graph.rs:204-230` |
| `stdp_sequential` (order-dependent strengthening between consecutive engrams) | `crates/fluctlightdb/src/graph.rs:308-346` |
| Spreading activation over the graph at recall | `crates/fluctlightdb/src/activation.rs:54-78` (`activate_from`), `:84-125` (`spread`) |

## 2. `sleep()` consolidation (local, no model)

| What | Where |
|---|---|
| Public entry `FluctlightBrain::sleep` (WAL append, then internal cycle) | `crates/fluctlightdb/src/brain.rs:1233-1236` |
| `sleep_internal` (re-key drain, cycle, schema capture, stage update, periodic compaction, checkpoint) | `crates/fluctlightdb/src/brain.rs:1238-1302` |
| `sleep_cycle`: forward-order replay of up to 16 engrams, cortex consolidation from text / neurons / optional caller-supplied vector, graph co-activation, sequential STDP, homeostatic downscale, threshold synapse removal, amygdala decay | `crates/fluctlightdb/src/sleep.rs:20-119` |
| Schema capture for eligibility-tagged engrams | `crates/fluctlightdb/src/capture_gate.rs:19-104` |
| Return type `SleepReport` (replays, consolidated, synapse-removal count, stage before/after, advanced) | `crates/fluctlightdb/src/types.rs:166-173` |
| Python binding `Brain.sleep()` | `crates/fluctlight-py/src/lib.rs:157-164` |

What the code does *not* do: `sleep_cycle` calls no LLM, no embedding model and no
network client. The only vector it touches is `episode.semantic_vector`, which is
whatever the caller supplied at write time (absent in the D1/D2 runs).

What the report does *not* contain: there is no "concepts formed" or "duplicates
rejected" field in `SleepReport`. Duplicate detection happens at write time
(`deduplicated` / `gate_rejected` in the `experience()` result); the D2 harness
reports those flags and `status()` deltas under their real names.

## 3. Decay and forgetting

| What | Where |
|---|---|
| Forgetting curve `R = exp(-Δt / S)`, stability from salience and rehearsals | `crates/fluctlightdb/src/forgetting.rs:17-61` (`MemoryTrace`: `stability`, `retention`, `rehearse`, `should_forget`) |
| Interference estimate from crowding | `crates/fluctlightdb/src/forgetting.rs:64-71` |
| Traces attached to the recall fabric | `crates/fluctlightdb/src/fabric_runtime.rs:78`, `:106`, `:220` |
| Homeostatic downscale of un-replayed synapses during sleep (default factor 0.98, `FLUCTLIGHT_SLEEP_DOWNSCALE`) | `crates/fluctlightdb/src/graph.rs:257-274`, called from `sleep.rs:20-119` |
| Threshold synapse removal during sleep | `crates/fluctlightdb/src/graph.rs:276-285` |
| Disuse weakening | `crates/fluctlightdb/src/graph.rs:287-296` |
| Amygdala tag decay per sleep | `crates/fluctlightdb/src/amygdala.rs:34-39` |
| Retention policy (age / salience; verified memories survive by default) | `crates/fluctlightdb/src/retention_policy.rs` (struct `RetentionPolicy`), applied in `crates/fluctlightdb/src/agent_runtime.rs:286-320` (`apply_retention`) |

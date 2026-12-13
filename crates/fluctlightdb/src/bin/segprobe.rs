//! Probe which segment of a v4 generation fails to deserialize (format triage). A v5
//! generation is one CRC-checked pack: it is probed as a whole.
use std::path::PathBuf;

fn probe<T: serde::de::DeserializeOwned>(dir: &std::path::Path, name: &str) {
    let t0 = std::time::Instant::now();
    match fluctlightdb::segment::read_segment::<T>(dir, name) {
        Ok(_) => println!("  {name:<22} OK   ({:?})", t0.elapsed()),
        Err(e) => println!("  {name:<22} FAIL {e} ({:?})", t0.elapsed()),
    }
}

fn main() {
    let dir = PathBuf::from(std::env::args().nth(1).expect("usage: segprobe <gen-dir>"));
    use fluctlightdb::*;
    if dir.join(manifest::PACK_FILE).exists() {
        let t0 = std::time::Instant::now();
        match manifest::load_v4_dir(&dir) {
            Ok(b) => println!(
                "  {:<22} OK   ({:?}, {} engrams)",
                manifest::PACK_FILE,
                t0.elapsed(),
                b.hippocampus.engrams.len()
            ),
            Err(e) => println!(
                "  {:<22} FAIL {e} ({:?})",
                manifest::PACK_FILE,
                t0.elapsed()
            ),
        }
        return;
    }
    probe::<life::LifeState>(&dir, "life");
    probe::<development::DevelopmentState>(&dir, "development");
    let t0 = std::time::Instant::now();
    match manifest::read_graph_segment(&dir) {
        Ok(_) => println!("  {:<22} OK   ({:?})", "graph", t0.elapsed()),
        Err(e) => println!("  {:<22} FAIL {e} ({:?})", "graph", t0.elapsed()),
    }
    probe::<hippocampus::Hippocampus>(&dir, "hippocampus");
    probe::<cortex::Cortex>(&dir, "cortex");
    probe::<amygdala::Amygdala>(&dir, "amygdala");
    probe::<prefrontal::Prefrontal>(&dir, "prefrontal");
    probe::<life::CoreMemoryStore>(&dir, "core_memories");
    probe::<autonomic::AutonomicState>(&dir, "autonomic");
    probe::<semantic::SemanticField>(&dir, "semantic");
    probe::<muon::MuonLane>(&dir, "muon");
    probe::<tau::TauLane>(&dir, "tau");
}

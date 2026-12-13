use std::path::PathBuf;
fn main() {
    let dir = PathBuf::from(std::env::args().nth(1).unwrap());
    let dev: fluctlightdb::development::DevelopmentState = if dir.join("development.seg").exists() {
        fluctlightdb::segment::read_segment(&dir, "development").unwrap()
    } else {
        // v5 generations keep every lane inside the brain.flp pack.
        fluctlightdb::manifest::load_v4_dir(&dir)
            .unwrap()
            .development
            .clone()
    };
    println!(
        "stage={:?} max_synapses={}",
        dev.stage,
        dev.stage.max_synapses()
    );
}

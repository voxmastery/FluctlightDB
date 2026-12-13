//! swarm-bus entry point (native CLI). Unix only, like the daemon it talks to.
#[cfg(unix)]
#[path = "../cli.rs"]
mod cli;

#[cfg(unix)]
fn main() {
    cli::main();
}

#[cfg(not(unix))]
fn main() {
    eprintln!("swarm-bus: Swarm Bus v2 needs Unix domain sockets (Linux/macOS); this platform is not supported yet");
    std::process::exit(2);
}

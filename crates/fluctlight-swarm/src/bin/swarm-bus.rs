//! swarm-bus entry point (native CLI). Unix socket on Linux/macOS, 127.0.0.1 TCP on Windows.
#[path = "../cli.rs"]
mod cli;

fn main() {
    cli::main();
}

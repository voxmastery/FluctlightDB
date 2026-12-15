//! swarm-busd entry point. On Linux/macOS the daemon serves a Unix domain socket; on Windows it
//! serves 127.0.0.1 over TCP and writes that address into the bus.sock file (Windows port).
mod daemon;

fn main() {
    daemon::main();
}

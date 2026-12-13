//! swarm-busd entry point. The daemon serves a Unix domain socket, so it is only built for
//! Unix targets; on other platforms the binary exits with a clear error.
#[cfg(unix)]
mod daemon;

#[cfg(unix)]
fn main() {
    daemon::main();
}

#[cfg(not(unix))]
fn main() {
    eprintln!("swarm-busd: Swarm Bus v2 needs Unix domain sockets (Linux/macOS); this platform is not supported yet");
    std::process::exit(2);
}

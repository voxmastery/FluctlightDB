//! swarm-bus: native CLI for the FluctlightDB Swarm Bus (drop-in for the v1 Python CLI).
//!
//! Hot commands (health/post/inbox/recall and the v2 verbs) talk to bus.sock directly.
//! Everything else (status, pack, --json, --topic, --deep, TCP transport, --help) is handed
//! to the full Python CLI `fluctlight-swarm-bus` (Python SDK).
use std::io::{Read, Write};
#[cfg(unix)]
use std::os::unix::net::UnixStream;
#[cfg(unix)]
use std::os::unix::process::CommandExt;

fn default_root() -> String {
    std::env::var("SWARM_ROOT").unwrap_or_else(|_| {
        std::env::temp_dir()
            .join("fluctlight-swarm")
            .to_string_lossy()
            .into_owned()
    })
}

#[cfg(unix)]
const PY_CLI: &str = "fluctlight-swarm-bus";
#[cfg(windows)]
const PY_CLI: &str = "fluctlight-swarm-bus.exe";

#[cfg(unix)]
fn run_python_cli(c: &std::path::Path, args: &[String]) -> ! {
    let e = std::process::Command::new(c).args(args).exec();
    eprintln!("swarm-bus: cannot exec {}: {}", c.display(), e);
    std::process::exit(2);
}

/// Windows has no exec(): run the Python CLI and pass its exit code through.
#[cfg(windows)]
fn run_python_cli(c: &std::path::Path, args: &[String]) -> ! {
    match std::process::Command::new(c).args(args).status() {
        Ok(st) => std::process::exit(st.code().unwrap_or(2)),
        Err(e) => {
            eprintln!("swarm-bus: cannot run {}: {}", c.display(), e);
            std::process::exit(2);
        }
    }
}

#[cfg(unix)]
fn connect() -> std::io::Result<UnixStream> {
    UnixStream::connect(sock_path())
}

/// Windows: bus.sock is a small file holding the daemon's "127.0.0.1:<port>".
#[cfg(windows)]
fn connect() -> std::io::Result<std::net::TcpStream> {
    let addr = std::fs::read_to_string(sock_path())?;
    let s = std::net::TcpStream::connect(addr.trim())?;
    let _ = s.set_nodelay(true);
    Ok(s)
}

/// Hand the command to the Python CLI: `$SWARM_BUS_PY`, else `fluctlight-swarm-bus` next to this
/// binary, else `fluctlight-swarm-bus` on PATH (installed by `pip install fluctlightdb`).
fn delegate(args: &[String]) -> ! {
    let me = std::env::current_exe()
        .ok()
        .and_then(|p| p.canonicalize().ok());
    let mut cands: Vec<std::path::PathBuf> = Vec::new();
    if let Ok(p) = std::env::var("SWARM_BUS_PY") {
        cands.push(p.into());
    }
    if let Some(d) = me.as_ref().and_then(|p| p.parent()) {
        cands.push(d.join(PY_CLI));
    }
    if let Some(path) = std::env::var_os("PATH") {
        for d in std::env::split_paths(&path) {
            cands.push(d.join(PY_CLI));
        }
    }
    for c in cands {
        if c.is_file() {
            run_python_cli(&c, args);
        }
    }
    eprintln!("swarm-bus: fluctlight-swarm-bus not found (needed for this command; pip install fluctlightdb or set SWARM_BUS_PY)");
    std::process::exit(2);
}

fn sock_path() -> String {
    std::env::var("SWARM_BUS_SOCK").unwrap_or_else(|_| format!("{}/bus.sock", default_root()))
}

fn wire(req: &str) -> String {
    let fail = |e: std::io::Error| -> ! {
        eprintln!("swarm-bus: daemon unreachable ({})", e);
        std::process::exit(2);
    };
    let mut s = connect().unwrap_or_else(|e| fail(e));
    let mut data = req.trim_end_matches('\n').to_string();
    data.push('\n');
    s.write_all(data.as_bytes()).unwrap_or_else(|e| fail(e));
    let mut buf: Vec<u8> = Vec::with_capacity(4096);
    let mut chunk = [0u8; 65536];
    loop {
        if buf.ends_with(b"\n.\n") || buf == b".\n" {
            break;
        }
        match s.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
            Err(e) => fail(e),
        }
    }
    let mut text = String::from_utf8_lossy(&buf).into_owned();
    if text.ends_with(".\n") {
        text.truncate(text.len() - 2);
    }
    while text.ends_with('\n') {
        text.pop();
    }
    text
}

fn check(resp: String) -> String {
    if resp.starts_with('!') {
        eprintln!("{}", resp);
        std::process::exit(1);
    }
    resp
}

fn q1(v: &str) -> String {
    let mut s = v.replace('%', "%25");
    for (a, b) in [
        ("|", "%7C"),
        (";", "%3B"),
        ("=", "%3D"),
        (">", "%3E"),
        ("\n", "%0A"),
        ("\r", "%0D"),
    ] {
        s = s.replace(a, b);
    }
    s
}

/// Python repr() for plain printable-ASCII strings; None when the Python CLI should format it.
fn pyrepr(s: &str) -> Option<String> {
    if !s.bytes().all(|c| (0x20..0x7f).contains(&c) && c != b'\\') {
        return None;
    }
    if s.contains('\'') && !s.contains('"') {
        Some(format!("\"{}\"", s))
    } else {
        Some(format!("'{}'", s.replace('\'', "\\'")))
    }
}

fn out_lines(resp: &str) {
    if !resp.is_empty() && resp != "-" {
        println!("{}", resp);
    }
}

fn kind_code(k: &str) -> Option<char> {
    Some(match k {
        "decision" => 'D',
        "contract" => 'C',
        "lock" => 'L',
        "handoff" => 'H',
        "question" => 'Q',
        "blocker" => 'B',
        "status" => 'S',
        _ => return None,
    })
}

pub fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let transport = std::env::var("SWARM_BUS_TRANSPORT").unwrap_or_default();
    if args.is_empty()
        || transport == "tcp"
        || (transport != "unix" && !std::path::Path::new(&sock_path()).exists())
    {
        delegate(&args);
    }
    let v2_env = std::env::var("SWARM_WIRE")
        .map(|v| v == "2")
        .unwrap_or(false);
    let env_agent = std::env::var("SWARM_AGENT").ok().filter(|a| !a.is_empty());
    let cmd = args[0].as_str();
    let rest = &args[1..];
    // tiny flag parser: any flag we do not know exactly -> let argparse (Python CLI) handle it
    let mut pos: Vec<String> = Vec::new();
    let mut opt: std::collections::HashMap<&str, String> = std::collections::HashMap::new();
    let mut files: Vec<String> = Vec::new();
    let mut flags: Vec<&str> = Vec::new();
    let (valued, boolean): (&[&str], &[&str]) = match cmd {
        "post" | "say" => (
            &[
                "--from",
                "--to",
                "--topic",
                "--kind",
                "--msg",
                "--message",
                "--file",
                "--as",
            ],
            &["--compact", "--v2"],
        ),
        "inbox" | "unread" => (
            &["--for", "--limit", "--since", "--as"],
            &["--include-self", "--compact", "--v2"],
        ),
        "recall" | "find" => (&["--query", "--limit", "--as"], &["--compact", "--v2"]),
        "converse" | "c" => (&["--as", "--cap"], &[]),
        "thread" | "since" | "show" | "dict" | "forget" => (&["--as", "--cap"], &[]),
        "health" => (&[], &[]),
        _ => delegate(&args),
    };
    let mut i = 0;
    while i < rest.len() {
        let a = rest[i].as_str();
        if a == "--" {
            pos.extend(rest[i + 1..].iter().cloned());
            break;
        }
        if let Some(k) = valued.iter().find(|k| **k == a) {
            if i + 1 >= rest.len() {
                delegate(&args);
            }
            if *k == "--file" {
                files.push(rest[i + 1].clone());
            } else {
                opt.insert(
                    if *k == "--message" { "--msg" } else { *k },
                    rest[i + 1].clone(),
                );
            }
            i += 2;
        } else if let Some(k) = boolean.iter().find(|k| **k == a) {
            flags.push(*k);
            i += 1;
        } else if a.starts_with("--")
            || (a.starts_with('-')
                && a.len() > 1
                && cmd != "converse"
                && cmd != "c"
                && cmd != "say"
                && cmd != "find")
        {
            delegate(&args);
        } else {
            pos.push(rest[i].clone());
            i += 1;
        }
    }
    let has = |f: &str| flags.contains(&f);
    let me = || -> String {
        opt.get("--as")
            .cloned()
            .or_else(|| env_agent.clone())
            .unwrap_or_else(|| {
                eprintln!("swarm-bus: who are you? pass --as <agent> or export SWARM_AGENT");
                std::process::exit(2);
            })
    };
    let me_or_anon = || -> String {
        opt.get("--as")
            .cloned()
            .or_else(|| env_agent.clone())
            .unwrap_or_else(|| "-".into())
    };
    let int = |k: &str, d: i64| -> i64 {
        match opt.get(k) {
            Some(v) => v.parse::<i64>().unwrap_or_else(|_| delegate(&args)),
            None => d,
        }
    };
    match cmd {
        "health" => {
            if !rest.is_empty() {
                delegate(&args);
            }
            println!("{}", check(wire("H")));
        }
        "say" => {
            if pos.is_empty() {
                eprintln!("say needs a v2 frame: K[>DST] [#TOPIC] [^REF] [+files] text");
                std::process::exit(2);
            }
            println!(
                "{}",
                check(wire(&format!(
                    "post {} {}",
                    me(),
                    pos.join(" ").replace('\n', "\\n")
                )))
            );
        }
        "post" => {
            let v2 = has("--v2") || (v2_env && pos.is_empty() && !opt.contains_key("--from"));
            if v2 && pos.len() == 1 && !opt.contains_key("--msg") {
                println!(
                    "{}",
                    check(wire(&format!(
                        "post {} {}",
                        me(),
                        pos[0].replace('\n', "\\n")
                    )))
                );
                return;
            }
            if pos.len() > 1 {
                delegate(&args);
            }
            let frame = if let Some(f) = pos.first() {
                f.clone()
            } else if let (Some(from), Some(msg)) = (
                opt.get("--from")
                    .cloned()
                    .or_else(|| if v2 { Some(me()) } else { None }),
                opt.get("--msg"),
            ) {
                let kind = opt.get("--kind").map(|s| s.as_str()).unwrap_or("status");
                let kc = kind_code(kind).unwrap_or_else(|| delegate(&args));
                let mut kv = format!("m={}", q1(msg));
                if !files.is_empty() {
                    kv.push_str(&format!(";f={}", q1(&files.join(","))));
                }
                let topic = opt
                    .get("--topic")
                    .map(|s| s.as_str())
                    .filter(|t| !t.is_empty())
                    .unwrap_or("-");
                format!(
                    "{}>{}|{}|{}|{}",
                    q1(&from),
                    q1(opt.get("--to").map(|s| s.as_str()).unwrap_or("all")),
                    kc,
                    q1(topic),
                    kv
                )
            } else {
                eprintln!("post needs a raw frame or --from and --msg");
                std::process::exit(2);
            };
            println!("{}", check(wire(&format!("P {}", frame))));
        }
        "unread" => {
            out_lines(&check(wire(&format!(
                "inbox {} {}",
                me(),
                int("--limit", 200)
            ))));
        }
        "inbox" => {
            if has("--v2") || (v2_env && !opt.contains_key("--for")) {
                let who = opt.get("--for").cloned().unwrap_or_else(&me);
                out_lines(&check(wire(&format!(
                    "inbox {} {}",
                    who,
                    int("--limit", 200)
                ))));
                return;
            }
            let agent = match opt.get("--for") {
                Some(a) => a.clone(),
                None => delegate(&args),
            };
            let line = format!(
                "I {} {} {}{}",
                agent,
                int("--limit", 20),
                opt.get("--since")
                    .map(|s| s.as_str())
                    .filter(|s| !s.is_empty())
                    .unwrap_or("-"),
                if has("--include-self") { " self" } else { "" }
            );
            let resp = check(wire(&line));
            if has("--compact") {
                out_lines(&resp);
            } else {
                let n = if resp == "-" || resp.is_empty() {
                    0
                } else {
                    resp.split('\n').count()
                };
                println!("inbox for {}: {}", agent, n);
                out_lines(&resp);
            }
        }
        "find" => {
            if pos.is_empty() {
                eprintln!("find needs a query");
                std::process::exit(2);
            }
            out_lines(&check(wire(&format!(
                "recall {} {} {}",
                me_or_anon(),
                int("--limit", 8),
                pos.join(" ").replace('\n', " ")
            ))));
        }
        "recall" => {
            let query = match opt.get("--query") {
                Some(q) => q.replace('\n', " "),
                None => delegate(&args),
            };
            if has("--v2") || v2_env {
                out_lines(&check(wire(&format!(
                    "recall {} {} {}",
                    me_or_anon(),
                    int("--limit", 8),
                    query
                ))));
                return;
            }
            let repr = if has("--compact") {
                String::new()
            } else {
                pyrepr(opt.get("--query").unwrap()).unwrap_or_else(|| delegate(&args))
            };
            let resp = check(wire(&format!("R {} {}", int("--limit", 8), query)));
            if has("--compact") {
                out_lines(&resp);
            } else {
                let n = if resp == "-" || resp.is_empty() {
                    0
                } else {
                    resp.split('\n').count()
                };
                println!("recall {}: {} hit(s)", repr, n);
                out_lines(&resp);
            }
        }
        "converse" | "c" => {
            // frames from args; a lone "-" (or no args with piped stdin) reads one frame per stdin line
            let mut frames: Vec<String> = Vec::new();
            for p in &pos {
                if p == "-" {
                    let mut s = String::new();
                    let _ = std::io::stdin().read_to_string(&mut s);
                    frames.extend(
                        s.lines()
                            .filter(|l| !l.trim().is_empty())
                            .map(|l| l.to_string()),
                    );
                } else {
                    frames.push(p.replace('\n', "\\n"));
                }
            }
            let mut req = format!("converse {} {} {}", me(), frames.len(), int("--cap", 200));
            for f in &frames {
                req.push('\n');
                req.push_str(f);
            }
            out_lines(&check(wire(&req)));
        }
        "thread" | "since" => {
            let Some(id) = pos.first() else {
                eprintln!("{} needs a base-36 frame id", cmd);
                std::process::exit(2);
            };
            let id = id.trim_start_matches('^');
            let req = if cmd == "thread" {
                format!("thread {} {}", me_or_anon(), id)
            } else {
                format!("since {} {} {}", me_or_anon(), id, int("--cap", 200))
            };
            out_lines(&check(wire(&req)));
        }
        "show" => {
            if pos.is_empty() {
                eprintln!("show needs one or more base-36 frame ids");
                std::process::exit(2);
            }
            out_lines(&check(wire(&format!(
                "show {} {}",
                me_or_anon(),
                pos.join(" ")
            ))));
        }
        "dict" => out_lines(&check(wire(&format!("dict {}", me_or_anon())))),
        "forget" => out_lines(&check(wire(&format!("forget {}", me())))),
        _ => delegate(&args),
    }
}

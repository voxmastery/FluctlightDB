//! End-to-end tests for swarm-busd over its Unix socket: v2 post/inbox/recall/thread,
//! v1 compatibility, error replies, journal durability across SIGKILL, and clean SIGTERM.
#![cfg(unix)]

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

fn temp_root(name: &str) -> PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let p = std::env::temp_dir().join(format!(
        "fl-swarm-test-{}-{}-{}",
        name,
        std::process::id(),
        nanos
    ));
    std::fs::create_dir_all(&p).unwrap();
    p
}

fn start(root: &Path) -> Child {
    let child = Command::new(env!("CARGO_BIN_EXE_swarm-busd"))
        .env("SWARM_ROOT", root)
        .env_remove("SWARM_BUS_SOCK")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn swarm-busd");
    let sock = root.join("bus.sock");
    let t0 = Instant::now();
    while UnixStream::connect(&sock).is_err() {
        assert!(
            t0.elapsed() < Duration::from_secs(10),
            "swarm-busd did not open bus.sock"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    child
}

struct Conn {
    r: BufReader<UnixStream>,
    w: UnixStream,
}

impl Conn {
    fn open(root: &Path) -> Conn {
        let s = UnixStream::connect(root.join("bus.sock")).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        Conn {
            w: s.try_clone().unwrap(),
            r: BufReader::new(s),
        }
    }

    fn req(&mut self, line: &str) -> Vec<String> {
        self.w.write_all(format!("{}\n", line).as_bytes()).unwrap();
        let mut out = Vec::new();
        loop {
            let mut l = String::new();
            let n = self.r.read_line(&mut l).unwrap();
            if n == 0 || l == ".\n" {
                return out;
            }
            out.push(l.trim_end_matches('\n').to_string());
        }
    }
}

fn terminate(child: &mut Child) {
    let _ = Command::new("kill")
        .arg("-TERM")
        .arg(child.id().to_string())
        .status();
    let t0 = Instant::now();
    loop {
        if let Some(st) = child.try_wait().unwrap() {
            assert!(st.success(), "swarm-busd exited with {:?}", st);
            return;
        }
        assert!(
            t0.elapsed() < Duration::from_secs(10),
            "swarm-busd ignored SIGTERM"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn v2_post_inbox_recall_thread() {
    let root = temp_root("v2");
    let mut d = start(&root);
    let mut c = Conn::open(&root);
    assert!(c.req("H")[0].starts_with("ok mem=0 "));
    assert_eq!(
        c.req("post terminal-a D #ci release build fails in pack_manifest"),
        vec!["ok 1"]
    );
    assert_eq!(c.req("post terminal-b S ^1 on it, bisecting"), vec!["ok 2"]);
    let inbox = c.req("inbox terminal-c");
    assert_eq!(inbox[0], "@D @a=terminal-a @b=terminal-b");
    assert_eq!(inbox[1], "1 aD #ci release build fails in pack_manifest");
    assert_eq!(inbox[2], "2 b on it, bisecting");
    // cursor advanced: nothing new ("-"), and dictionary codes are not re-sent
    assert_eq!(c.req("inbox terminal-c"), vec!["-"]);
    let hits = c.req("recall terminal-c 8 pack_manifest");
    assert_eq!(hits, vec!["1 aD #ci release build fails in pack_manifest"]);
    let thread = c.req("thread terminal-c 1");
    assert!(
        thread.iter().any(|l| l.contains("bisecting")),
        "{:?}",
        thread
    );
    terminate(&mut d);
    assert!(
        !root.join("bus.sock").exists(),
        "socket removed on clean shutdown"
    );
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn v1_wire_and_errors() {
    let root = temp_root("v1");
    let mut d = start(&root);
    let mut c = Conn::open(&root);
    c.req("post terminal-a D #ci release build fails");
    let v1 = c.req("I terminal-c 5");
    assert_eq!(v1.len(), 1);
    assert!(
        v1[0].starts_with("terminal-a>all|D|ci|m=release build fails;id="),
        "{:?}",
        v1
    );
    let err = c.req("bogus");
    assert!(err[0].starts_with("!400 unknown op"), "{:?}", err);
    let too_long = format!("post terminal-a S {}", "x".repeat(70 << 10));
    assert!(c.req(&too_long)[0].starts_with("!413"));
    terminate(&mut d);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn acked_posts_survive_sigkill() {
    let root = temp_root("durable");
    let mut d = start(&root);
    {
        let mut c = Conn::open(&root);
        for i in 0..50 {
            let r = c.req(&format!(
                "post agent-{} S #dur durability probe {}",
                i % 4,
                i
            ));
            assert_eq!(r, vec![format!("ok {}", radix36(i + 1))]);
        }
    }
    d.kill().unwrap();
    d.wait().unwrap();
    let mut d = start(&root);
    let mut c = Conn::open(&root);
    assert!(
        c.req("H")[0].starts_with("ok mem=50 "),
        "all acked posts reloaded from the journal"
    );
    let inbox = c.req("inbox fresh-reader");
    assert_eq!(
        inbox
            .iter()
            .filter(|l| l.contains("durability probe"))
            .count(),
        50
    );
    terminate(&mut d);
    let _ = std::fs::remove_dir_all(&root);
}

fn radix36(mut n: u32) -> String {
    const B: &[u8] = b"0123456789abcdefghijklmnopqrstuvwxyz";
    let mut s = Vec::new();
    loop {
        s.push(B[(n % 36) as usize]);
        n /= 36;
        if n == 0 {
            break;
        }
    }
    s.reverse();
    String::from_utf8(s).unwrap()
}

#[test]
fn second_daemon_is_refused() {
    let root = temp_root("lock");
    let mut d = start(&root);
    let st = Command::new(env!("CARGO_BIN_EXE_swarm-busd"))
        .env("SWARM_ROOT", &root)
        .env_remove("SWARM_BUS_SOCK")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .unwrap();
    assert_eq!(
        st.code(),
        Some(3),
        "second daemon must exit instead of taking over"
    );
    let mut c = Conn::open(&root);
    assert!(
        c.req("H")[0].starts_with("ok "),
        "first daemon still serves its socket"
    );
    terminate(&mut d);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn converse_batch_is_all_or_nothing() {
    let root = temp_root("batch");
    let mut d = start(&root);
    let s = UnixStream::connect(root.join("bus.sock")).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
    let mut w = s.try_clone().unwrap();
    let mut r = BufReader::new(s);
    // the second frame decodes to blank text, which only do_post's rules reject
    w.write_all(b"converse terminal-a 2\nS hello\nS \\n\n")
        .unwrap();
    let mut first = String::new();
    r.read_line(&mut first).unwrap();
    assert!(first.starts_with("!400 frame 2:"), "{}", first);
    let mut term = String::new();
    r.read_line(&mut term).unwrap();
    let mut c = Conn::open(&root);
    assert!(
        c.req("H")[0].starts_with("ok mem=0 "),
        "nothing from the rejected batch was posted"
    );
    terminate(&mut d);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn file_paths_round_trip() {
    let root = temp_root("files");
    let mut d = start(&root);
    let mut c = Conn::open(&root);
    assert_eq!(
        c.req("post terminal-a L +report%2520final.txt,a%5Cnb.rs taking both"),
        vec!["ok 1"]
    );
    let dump = c.req("inbox terminal-b").join("\n");
    assert!(dump.contains("+report%2520final.txt,a%5Cnb.rs"), "{}", dump);
    terminate(&mut d);
    let _ = std::fs::remove_dir_all(&root);
}

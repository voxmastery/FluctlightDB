//! `fluctlight-embed` — encode text, compare similarity, fetch/verify models, and run the
//! reproducible paraphrase/latency benchmark for the built-in embedders.

use fluctlight_embed::{cosine, load, models, Embedder, Tier};
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Instant;

const USAGE: &str = "fluctlight-embed <command>

  models                         list pinned models and cache status
  fetch <model>                  download + sha256-verify a model into the cache
  verify <model>                 re-verify cached files
  encode [opts] <text>           print the embedding as JSON
  sim [opts] <text-a> <text-b>   cosine similarity
  bench --pairs F [--static-dir D] [--neural-dir D] [--out F] [--iters N]

options:
  --tier static|resonance|lexical|neural   (default: resonance)
  --model <id>                             use a cached/fetched registry model
  --dir <path>                             use a local model directory
";

fn take(args: &mut Vec<String>, flag: &str) -> Option<String> {
    let i = args.iter().position(|a| a == flag)?;
    if i + 1 >= args.len() {
        return None;
    }
    let v = args.remove(i + 1);
    args.remove(i);
    Some(v)
}

fn embedder(args: &mut Vec<String>) -> Result<Box<dyn Embedder>, String> {
    let tier = Tier::parse(&take(args, "--tier").unwrap_or_else(|| "resonance".into()))
        .map_err(|e| e.to_string())?;
    let dir = match (take(args, "--dir"), take(args, "--model")) {
        (Some(d), _) => Some(PathBuf::from(d)),
        (None, Some(m)) => Some(models::resolve(&m, true).map_err(|e| e.to_string())?),
        (None, None) if tier == Tier::Lexical => None,
        (None, None) => {
            let id = if tier == Tier::Neural {
                "all-MiniLM-L6-v2"
            } else {
                "potion-base-8M"
            };
            Some(models::resolve(id, true).map_err(|e| e.to_string())?)
        }
    };
    load(tier, dir.as_deref()).map_err(|e| e.to_string())
}

fn percentile(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let idx = ((sorted.len() as f64 - 1.0) * p).round() as usize;
    sorted[idx]
}

fn bench_lane(
    e: &dyn Embedder,
    memories: &[String],
    queries: &[String],
    iters: usize,
) -> serde_json::Value {
    let mem: Vec<Vec<f32>> = memories.iter().map(|m| e.embed(m)).collect();
    let (mut r1, mut r3, mut mrr) = (0usize, 0usize, 0f64);
    for (qi, q) in queries.iter().enumerate() {
        let qv = e.embed(q);
        let target = cosine(&qv, &mem[qi]);
        let rank = 1 + mem
            .iter()
            .enumerate()
            .filter(|(j, m)| *j != qi && cosine(&qv, m) >= target)
            .count();
        if rank == 1 {
            r1 += 1;
        }
        if rank <= 3 {
            r3 += 1;
        }
        mrr += 1.0 / rank as f64;
    }
    let mut lat = Vec::new();
    let all: Vec<&String> = memories.iter().chain(queries.iter()).collect();
    for _ in 0..iters {
        for t in &all {
            let s = Instant::now();
            std::hint::black_box(e.embed(t));
            lat.push(s.elapsed().as_secs_f64() * 1e6);
        }
    }
    lat.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let n = queries.len() as f64;
    serde_json::json!({
        "embedder": e.name(),
        "dim": e.dim(),
        "recall_at_1": r1 as f64 / n,
        "recall_at_3": r3 as f64 / n,
        "mrr": (mrr / n * 10000.0).round() / 10000.0,
        "hits_at_1": r1,
        "hits_at_3": r3,
        "latency_us_p50": (percentile(&lat, 0.5) * 10.0).round() / 10.0,
        "latency_us_p95": (percentile(&lat, 0.95) * 10.0).round() / 10.0,
        "latency_samples": lat.len(),
    })
}

fn run(mut args: Vec<String>) -> Result<(), String> {
    if args.is_empty() {
        return Err(USAGE.into());
    }
    let cmd = args.remove(0);
    match cmd.as_str() {
        "models" => {
            println!("cache: {}", models::cache_root().display());
            for m in models::REGISTRY {
                println!(
                    "{:<18} {:?} {} @ {} ({}) cached={}",
                    m.id,
                    m.kind,
                    m.repo,
                    &m.revision[..8],
                    m.license,
                    models::is_cached(m)
                );
            }
        }
        "fetch" | "verify" => {
            let id = args.first().ok_or("missing model id")?;
            let spec = models::find(id).ok_or_else(|| format!("unknown model {id}"))?;
            let dir = if cmd == "fetch" {
                models::fetch(spec).map_err(|e| e.to_string())?
            } else {
                models::model_dir(spec)
            };
            models::verify(spec, &dir).map_err(|e| e.to_string())?;
            println!("ok {} -> {}", spec.id, dir.display());
        }
        "encode" => {
            let e = embedder(&mut args)?;
            let text = args.join(" ");
            let s = Instant::now();
            let v = e.embed(&text);
            eprintln!(
                "{} dim={} {:.1}us",
                e.name(),
                v.len(),
                s.elapsed().as_secs_f64() * 1e6
            );
            println!("{}", serde_json::to_string(&v).map_err(|e| e.to_string())?);
        }
        "sim" => {
            let e = embedder(&mut args)?;
            if args.len() != 2 {
                return Err("sim needs exactly two texts".into());
            }
            println!("{:.4}", cosine(&e.embed(&args[0]), &e.embed(&args[1])));
        }
        "bench" => {
            let pairs = take(&mut args, "--pairs").ok_or("--pairs required")?;
            let iters: usize = take(&mut args, "--iters")
                .and_then(|v| v.parse().ok())
                .unwrap_or(20);
            let raw = std::fs::read(&pairs).map_err(|e| e.to_string())?;
            let mut v: serde_json::Value =
                serde_json::from_slice(&raw).map_err(|e| e.to_string())?;
            if let Some(d) = take(&mut args, "--static-dir") {
                v["_static_dir"] = serde_json::json!(d);
            }
            if let Some(d) = take(&mut args, "--neural-dir") {
                v["_neural_dir"] = serde_json::json!(d);
            }
            let out_path = take(&mut args, "--out");
            let mut out = serde_json::Map::new();
            out.insert("pairs_file".into(), serde_json::json!(pairs));
            let mut lanes = serde_json::Map::new();
            let lanes_for = |set: &str,
                             list: &serde_json::Value,
                             lanes: &mut serde_json::Map<String, serde_json::Value>|
             -> Result<(), String> {
                let items = list.as_array().ok_or("pairs must be arrays")?;
                let mem: Vec<String> = items
                    .iter()
                    .map(|p| p["memory"].as_str().unwrap_or("").to_string())
                    .collect();
                let qs: Vec<String> = items
                    .iter()
                    .map(|p| p["query"].as_str().unwrap_or("").to_string())
                    .collect();
                let mut res = serde_json::Map::new();
                res.insert("n".into(), serde_json::json!(items.len()));
                let mut specs: Vec<(&str, Tier, Option<PathBuf>)> =
                    vec![("lexical_resonance_only", Tier::Lexical, None)];
                if let Some(d) = v.get("_static_dir").and_then(|d| d.as_str()) {
                    specs.push(("static", Tier::Static, Some(d.into())));
                    specs.push(("static_plus_resonance", Tier::Resonance, Some(d.into())));
                }
                if let Some(d) = v.get("_neural_dir").and_then(|d| d.as_str()) {
                    specs.push(("neural_transformer", Tier::Neural, Some(d.into())));
                }
                for (name, tier, dir) in specs {
                    let e = load(tier, dir.as_deref()).map_err(|e| e.to_string())?;
                    res.insert(name.into(), bench_lane(e.as_ref(), &mem, &qs, iters));
                }
                lanes.insert(set.into(), serde_json::Value::Object(res));
                Ok(())
            };
            for set in ["paraphrase", "identifier"] {
                if let Some(list) = v.get(set) {
                    lanes_for(set, list, &mut lanes)?;
                }
            }
            out.insert("sets".into(), serde_json::Value::Object(lanes));
            out.insert("iters".into(), serde_json::json!(iters));
            out.insert(
                "threads".into(),
                serde_json::json!(std::thread::available_parallelism()
                    .map(|n| n.get())
                    .unwrap_or(1)),
            );
            let text = serde_json::to_string_pretty(&serde_json::Value::Object(out))
                .map_err(|e| e.to_string())?;
            match out_path {
                Some(p) => std::fs::write(&p, text + "\n").map_err(|e| e.to_string())?,
                None => println!("{text}"),
            }
        }
        _ => return Err(USAGE.into()),
    }
    Ok(())
}

fn main() -> ExitCode {
    match run(std::env::args().skip(1).collect()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{e}");
            ExitCode::FAILURE
        }
    }
}

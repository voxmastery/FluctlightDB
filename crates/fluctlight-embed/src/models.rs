//! Pinned model registry + local cache with SHA-256 verification.
//!
//! Weights are never committed to git or bundled into wheels. `fetch` downloads a pinned
//! Hugging Face revision (via the system `curl`) into the cache and verifies every file.
//!
//! Cache location (first match wins): `FLUCTLIGHT_MODEL_DIR`, `$XDG_CACHE_HOME/fluctlightdb/models`,
//! `%LOCALAPPDATA%\\fluctlightdb\\models`, `~/.cache/fluctlightdb/models`.
//! Set `FLUCTLIGHT_OFFLINE=1` to forbid network access.

use crate::sha256::file_hex_digest;
use crate::{err, EmbedError, Result};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModelKind {
    /// Tier 1 static table.
    Static,
    /// Tier 2 BERT encoder.
    Transformer,
}

#[derive(Debug, Clone, Copy)]
pub struct ModelSpec {
    pub id: &'static str,
    pub repo: &'static str,
    pub revision: &'static str,
    pub kind: ModelKind,
    pub license: &'static str,
    /// (file name, sha256)
    pub files: &'static [(&'static str, &'static str)],
}

pub const POTION_BASE_8M: ModelSpec = ModelSpec {
    id: "potion-base-8M",
    repo: "minishlab/potion-base-8M",
    revision: "bf8b056651a2c21b8d2565580b8569da283cab23",
    kind: ModelKind::Static,
    license: "MIT",
    files: &[
        (
            "config.json",
            "2a6ac0e9aaa356a68a5688070db78fc3a464fefe85d2f06a1905ce3718687553",
        ),
        (
            "tokenizer.json",
            "e67e803f624fb4d67dea1c730d06e1067e1b14d830e2c2202569e3ef0f70bb50",
        ),
        (
            "model.safetensors",
            "f65d0f325faadc1e121c319e2faa41170d3fa07d8c89abd48ca5358d9a223de2",
        ),
    ],
};

pub const ALL_MINILM_L6_V2: ModelSpec = ModelSpec {
    id: "all-MiniLM-L6-v2",
    repo: "sentence-transformers/all-MiniLM-L6-v2",
    revision: "1110a243fdf4706b3f48f1d95db1a4f5529b4d41",
    kind: ModelKind::Transformer,
    license: "Apache-2.0",
    files: &[
        (
            "config.json",
            "953f9c0d463486b10a6871cc2fd59f223b2c70184f49815e7efbcab5d8908b41",
        ),
        (
            "tokenizer.json",
            "be50c3628f2bf5bb5e3a7f17b1f74611b2561a3a27eeab05e5aa30f411572037",
        ),
        (
            "model.safetensors",
            "53aa51172d142c89d9012cce15ae4d6cc0ca6895895114379cacb4fab128d9db",
        ),
    ],
};

pub const REGISTRY: &[ModelSpec] = &[POTION_BASE_8M, ALL_MINILM_L6_V2];

pub fn find(id: &str) -> Option<&'static ModelSpec> {
    REGISTRY.iter().find(|m| m.id.eq_ignore_ascii_case(id))
}

pub fn cache_root() -> PathBuf {
    let env = |k: &str| {
        std::env::var_os(k)
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
    };
    if let Some(p) = env("FLUCTLIGHT_MODEL_DIR") {
        return p;
    }
    if let Some(p) = env("XDG_CACHE_HOME") {
        return p.join("fluctlightdb").join("models");
    }
    if cfg!(windows) {
        if let Some(p) = env("LOCALAPPDATA") {
            return p.join("fluctlightdb").join("models");
        }
    }
    let home = env("HOME")
        .or_else(|| env("USERPROFILE"))
        .unwrap_or_else(|| PathBuf::from("."));
    home.join(".cache").join("fluctlightdb").join("models")
}

pub fn model_dir(spec: &ModelSpec) -> PathBuf {
    cache_root().join(spec.id)
}

pub fn file_url(spec: &ModelSpec, file: &str) -> String {
    format!(
        "https://huggingface.co/{}/resolve/{}/{}",
        spec.repo, spec.revision, file
    )
}

/// Verify every pinned file in `dir`.
pub fn verify(spec: &ModelSpec, dir: &Path) -> Result<()> {
    for (f, sha) in spec.files {
        let p = dir.join(f);
        let got = file_hex_digest(&p).map_err(|e| EmbedError(format!("{}: {e}", p.display())))?;
        if got != *sha {
            return err(format!(
                "{}: sha256 mismatch (got {got}, want {sha})",
                p.display()
            ));
        }
    }
    Ok(())
}

pub fn is_cached(spec: &ModelSpec) -> bool {
    let d = model_dir(spec);
    spec.files.iter().all(|(f, _)| d.join(f).is_file())
}

fn offline() -> bool {
    matches!(
        std::env::var("FLUCTLIGHT_OFFLINE").as_deref(),
        Ok("1") | Ok("true") | Ok("yes")
    )
}

/// Exclusively create a per-process, per-call temporary download file so concurrent
/// fetches never share (or delete) each other's partial downloads.
fn unique_part_file(dir: &Path, file: &str) -> Result<PathBuf> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    for _ in 0..64 {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.subsec_nanos())
            .unwrap_or(0);
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let p = dir.join(format!(".{file}.{}.{nanos}.{n}.part", std::process::id()));
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&p)
        {
            Ok(_) => return Ok(p),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e.into()),
        }
    }
    err("could not create a unique temporary download file")
}

/// Download one pinned file to `tmp`, verify its hash, then move it into place.
fn download_verified(spec: &ModelSpec, f: &str, sha: &str, tmp: &Path, dest: &Path) -> Result<()> {
    let status = std::process::Command::new("curl")
        .args(["-fsSL", "--retry", "3", "-o"])
        .arg(tmp)
        .arg(file_url(spec, f))
        .status()
        .map_err(|e| EmbedError(format!("could not run curl: {e}")))?;
    if !status.success() {
        return err(format!("download failed for {f} ({status})"));
    }
    let got = file_hex_digest(tmp)?;
    if got != sha {
        return err(format!("{f}: sha256 mismatch after download (got {got})"));
    }
    std::fs::rename(tmp, dest)?;
    Ok(())
}

/// Ensure `spec` is in the cache (download + verify missing/corrupt files) and return its dir.
pub fn fetch(spec: &ModelSpec) -> Result<PathBuf> {
    let dir = model_dir(spec);
    std::fs::create_dir_all(&dir)?;
    for (f, sha) in spec.files {
        let dest = dir.join(f);
        if dest.is_file() && file_hex_digest(&dest).ok().as_deref() == Some(*sha) {
            continue;
        }
        if offline() {
            return err(format!(
                "{} missing from cache and FLUCTLIGHT_OFFLINE is set",
                dest.display()
            ));
        }
        let tmp = unique_part_file(&dir, f)?;
        let result = download_verified(spec, f, sha, &tmp, &dest);
        if result.is_err() {
            // never leave partial downloads behind, whatever step failed
            let _ = std::fs::remove_file(&tmp);
        }
        result?;
    }
    Ok(dir)
}

/// Resolve a model id to a verified directory, downloading or repairing only when allowed.
pub fn resolve(id: &str, download: bool) -> Result<PathBuf> {
    let spec = find(id).ok_or_else(|| EmbedError(format!("unknown model {id}")))?;
    if is_cached(spec) {
        let dir = model_dir(spec);
        match verify(spec, &dir) {
            Ok(()) => return Ok(dir),
            Err(e) if !download => return Err(e),
            Err(_) => {} // repair below
        }
    } else if !download {
        return err(format!(
            "{id} is not cached; run `fluctlight-embed fetch {id}`"
        ));
    }
    // fetch() re-downloads every missing or hash-mismatched file
    fetch(spec)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registry_is_pinned() {
        for m in REGISTRY {
            assert_eq!(m.revision.len(), 40);
            for (_, sha) in m.files {
                assert_eq!(sha.len(), 64);
            }
        }
        assert!(find("POTION-base-8m").is_some());
        assert!(file_url(&POTION_BASE_8M, "config.json").contains("/resolve/bf8b0566"));
    }

    #[test]
    fn part_files_are_unique() {
        let dir = std::env::temp_dir().join(format!("fl-embed-part-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let a = unique_part_file(&dir, "model.safetensors").unwrap();
        let b = unique_part_file(&dir, "model.safetensors").unwrap();
        assert_ne!(a, b);
        assert!(a.is_file() && b.is_file());
        std::fs::remove_dir_all(&dir).ok();
    }
}

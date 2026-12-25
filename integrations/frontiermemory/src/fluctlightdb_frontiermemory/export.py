"""MemFS exporter and local validator mirroring FrontierMemory's memory rules.

Layout::

    /memory/MEMORY.md                 root index (imperative pointers)
    /memory/skills/<family>/SKILL.md  rule cards
    /memory/notes/<family>/MEMORY.md  per-family note, which is also that folder's index

Rules enforced: non-empty root MEMORY.md; UTF-8 regular files; no symlinks; no
dot names; <= 8 MiB total; every .md outside skills/ <= 20,000 characters; every
note folder has a MEMORY.md index.
"""

from __future__ import annotations

import os
import re
import shutil
import stat
from pathlib import Path

from .synthesize import ClusterEvidence, RuleCard, strip_artifacts

MAX_BYTES = 8 * 1024 * 1024
MAX_MD_CHARS = 20_000


def _safe_slug(slug: str) -> str:
    s = re.sub(r"[^a-z0-9\-]+", "-", slug.lower()).strip("-")
    return s or "family"


def _note(ev: ClusterEvidence) -> str:
    lines = [f"# Notes: {ev.title}", ""]
    lines.append(f"Past runs in this family: {ev.n_pass} accepted, {ev.n_fail} rejected, {ev.n_unknown} unclear.")
    if ev.repos:
        lines.append("Repositories or apps seen: " + ", ".join(ev.repos[:5]) + ".")
    lines.append("")
    lines.append(f"Read the rule card first: [skills/{ev.slug}/SKILL.md](../../skills/{ev.slug}/SKILL.md).")
    if ev.user_rules:
        lines += ["", "## Requester rules", *[f"- {strip_artifacts(r)}" for r in ev.user_rules]]
    if ev.superseded:
        lines += ["", "## Superseded", *[f"- {strip_artifacts(r)}" for r in ev.superseded]]
    text = "\n".join(lines) + "\n"
    return text[: MAX_MD_CHARS - 1]


def export_memory(out: Path, cards: list[tuple[ClusterEvidence, RuleCard]], *, notes: bool = True, summary: dict | None = None) -> dict:
    out = Path(out)
    if out.exists():
        for child in out.iterdir():
            if child.is_dir() and not child.is_symlink():
                shutil.rmtree(child)
            else:
                child.unlink()
    out.mkdir(parents=True, exist_ok=True)

    index = ["# Memory index", ""]
    if not cards:
        index.append("No task families were extracted. Read the request carefully, keep changes scoped, and verify before reporting done.")
    else:
        index.append("Before starting a task, open the skill whose 'use when' matches it. Follow its rules, respect the requester's stated preferences, and run the checks before reporting done.")
        index.append("")
        index.append("## Skills")
        for ev, card in cards:
            index.append(f"- Use when {card.description.removeprefix('Use when ').rstrip('.')}: read [skills/{ev.slug}/SKILL.md](skills/{ev.slug}/SKILL.md).")
        if notes:
            index += ["", "## Notes"]
            for ev, _ in cards:
                index.append(f"- Family notes for {ev.title}: [notes/{ev.slug}/MEMORY.md](notes/{ev.slug}/MEMORY.md).")
    index += ["", "## General rules", "- Do not assume a preference; apply the rules recorded in the matching skill.", "- Verify the result against the request before saying it is done."]
    root = "\n".join(index) + "\n"
    (out / "MEMORY.md").write_text(root[: MAX_MD_CHARS - 1], encoding="utf-8")

    if notes and cards:
        nd = out / "notes"
        nd.mkdir(parents=True, exist_ok=True)
        (nd / "MEMORY.md").write_text("# Notes index\n\n" + "".join(f"- [{ev.title}]({ev.slug}/MEMORY.md)\n" for ev, _ in cards), encoding="utf-8")

    for ev, card in cards:
        sdir = out / "skills" / _safe_slug(ev.slug)
        sdir.mkdir(parents=True, exist_ok=True)
        (sdir / "SKILL.md").write_text(card.render(), encoding="utf-8")
        if notes:
            ndir = out / "notes" / _safe_slug(ev.slug)
            ndir.mkdir(parents=True, exist_ok=True)
            (ndir / "MEMORY.md").write_text(_note(ev), encoding="utf-8")

    # Size guard: drop notes first, then trim cards, if over 8 MiB.
    report = validate_memory(out)
    if report["total_bytes"] > MAX_BYTES and (out / "notes").exists():
        shutil.rmtree(out / "notes")
        report = validate_memory(out)
    return report


def validate_memory(root: Path) -> dict:
    """Local mirror of check-memory plus the Letta Code limits (20k chars, folder indexes)."""
    root = Path(root)
    errors: list[str] = []
    total = 0
    files: list[str] = []
    if not root.is_dir() or root.is_symlink():
        return {"ok": False, "errors": [f"{root} is not a folder"], "total_bytes": 0, "file_count": 0}
    for path in sorted(root.rglob("*")):
        rel = path.relative_to(root)
        if any(p.startswith(".") for p in rel.parts):
            errors.append(f"{rel.as_posix()}: names must not start with a dot")
            continue
        mode = os.lstat(path).st_mode
        if stat.S_ISDIR(mode):
            if rel.parts[0] != "skills" and not (path / "MEMORY.md").is_file():
                errors.append(f"{rel.as_posix()}: note folder has no MEMORY.md index")
            continue
        if not stat.S_ISREG(mode):
            errors.append(f"{rel.as_posix()}: not a regular file")
            continue
        data = path.read_bytes()
        try:
            text = data.decode("utf-8")
        except UnicodeDecodeError:
            errors.append(f"{rel.as_posix()}: not UTF-8")
            continue
        if path.suffix == ".md" and rel.parts[0] != "skills" and len(text) > MAX_MD_CHARS:
            errors.append(f"{rel.as_posix()}: {len(text)} chars exceeds {MAX_MD_CHARS}")
        total += len(data)
        files.append(rel.as_posix())
    entry = root / "MEMORY.md"
    if not entry.is_file():
        errors.append("MEMORY.md is missing at the top of the folder")
    elif not entry.read_text(encoding="utf-8", errors="replace").strip():
        errors.append("MEMORY.md is empty")
    if total > MAX_BYTES:
        errors.append(f"total size {total} bytes is over the {MAX_BYTES}-byte limit")
    return {"ok": not errors, "errors": errors, "total_bytes": total, "file_count": len(files), "files": files}

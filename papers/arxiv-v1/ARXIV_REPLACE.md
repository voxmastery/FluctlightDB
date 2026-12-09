# arXiv replacement (v1 → v2) — FluctlightDB

**Live:** [arXiv:2608.12365v2](https://arxiv.org/abs/2608.12365v2). v1 (submitted 2026-07-10) remains available.

## Why a replacement is owed

v1's abstract reports **99.0%** LoCoMo evidence recall. That figure was retracted on
2026-07-16: it was an artifact of applying `expand_session_neighbors(±3)` *after* retrieval,
crediting neighbours that were never retrieved. A trivial BM25 baseline also reaches ~99%
under that protocol, so it distinguishes nothing.

`main.tex` has carried the corrected numbers since 2026-07-16 and was rebuilt on 2026-09-04.
v2 is https://arxiv.org/abs/2608.12365v2. v1 remains available and still reports the retracted 99.0% headline.

| | arXiv v1 (live) | local `main.tex` (correct) |
|---|---|---|
| LoCoMo headline | 99.0% (retracted) | **96.8%** @k=150 raw, no expansion |
| tight-k | not reported | **72.6%** @k=5 (MiniLM) / 75.1% (mpnet) |
| E2E QA | not reported | ≈85% @k=15 (retrieval-bound) |
| provenance conflict (n=50) | **absent** | 18% top-1 shared-brain vs 100% isolated |

## Procedure

arXiv calls this a **replacement**. The identifier stays `2608.12365`; it becomes **v2**.
v1 remains permanently accessible — correct practice for a correction, not a problem.

1. Log in at <https://arxiv.org> with the submitting account → user dashboard → find the
   article → **Replace**.
2. Upload `papers/arxiv-v1/fluctlightdb-arxiv-source.zip`
   (`main.tex`, `references.bib`, `main.bbl`, `figures/*.pdf`, flat layout).
   Rebuild it first with `bash papers/arxiv-v1/build.sh` if `main.tex` changed.
3. **Update the abstract in the metadata form.** arXiv's abstract is a metadata field, *not*
   extracted from the PDF — uploading alone leaves the retracted "99.0%" on the listing page forever.
   Paste the plain-text abstract (strip LaTeX; `build.sh` does not generate this, see below).
4. Fill **Comments**, e.g.:

   > v2: corrects the LoCoMo headline. v1 reported the retracted 99.0% evidence recall, an artifact of ±3
   > neighbor expansion applied after retrieval; the honest raw figure with no expansion is
   > 96.8% @k=150 and 72.6% @k=5. Adds tight-k results, an end-to-end QA figure, and a graded
   > provenance-conflict suite (18% top-1 shared-brain vs 100% isolated).

5. Submit. Moderation is typically same-day; announcements go out Sun–Fri 20:00 ET, so expect
   v2 live within about one business day.

### The plain-text abstract

Ready to paste: **`papers/arxiv-v1/abstract-plain.txt`** (single line, no LaTeX, no hard wraps).

**arXiv caps the abstract metadata field at 1,920 characters.** The paper's own abstract is 2,241
and is rejected as-is, so this file is a trimmed variant: every corrected number is kept
(96.8% @k=150 raw, 72.6% @k=5, 93.4% LongMemEval recall@8 (97.6%: July 2026 frozen run, did not reproduce; 97.4% E2E: July 2026 locked run, not re-run), BEIR 0.646, the 18% provenance
disclosure) and only prose was cut — the mpnet variants, one framing clause, and some
explanatory asides. It lands at 1,879 characters. Re-check the count after any edit:
`wc -c papers/arxiv-v1/abstract-plain.txt`.

Do **not** copy the abstract out of `main.pdf` — text extraction inserts a hard line break
roughly every 90 characters and leaves stray spaces before punctuation (`predicate ;`,
`query .`) where italics were rendered.

Regenerate it after any edit to the abstract in `main.tex`:

```bash
sed -n '/\\begin{abstract}/,/\\end{abstract}/p' papers/arxiv-v1/main.tex \
  | sed -e '1d;$d' | tr '\n' ' ' \
  | sed -e 's/\\textbf{\([^}]*\)}/\1/g' -e 's/\\emph{\([^}]*\)}/\1/g' \
        -e 's/\\texttt{\([^}]*\)}/\1/g' -e 's/\$k{=}\([0-9]*\)\$/k=\1/g' \
        -e 's/\$\\approx\$//g' -e 's/(\$n{=}\([0-9]*\)\$)/(n=\1)/g' \
        -e 's/\\%/%/g' -e 's/1{,}982/1,982/g' -e 's/---/ -- /g' \
        -e 's/\\ / /g' -e 's/\\_/_/g' -e 's/  */ /g'
```

## After v2 announces

- `CITATION.cff`, `benchmarks/results/paper-2026-07-09.json`, and the public results copies cite https://arxiv.org/abs/2608.12365v2.
- `scripts/sync-paper-public.sh` and `papers/public/index.html` link https://arxiv.org/abs/2608.12365v2.
  **Edit the script, not only `papers/public/index.html`** — the HTML is generated from a heredoc
  inside it and a direct edit is overwritten on the next sync. (That is how the retracted 99.0%
  survived in the published site for two months.)
- `README.md` already links `arXiv:2608.12365` (version-agnostic, no change needed).

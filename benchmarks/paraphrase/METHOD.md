# M1 paraphrase cue set v1 (frozen)

**File:** `benchmarks/paraphrase/cues_v1.json`
**sha256:** `d1f00b2f04beb1d4254746ce97d5503d7c5a74ebe49577852c4a19c08c8d8932`
**Source:** LoCoMo `locomo10.json` (sha256 recorded inside the cue file as `source_sha256`).
Frozen on 2026-12-11, before any system was run on it.

## Selection (deterministic, `build_cues.py`)
For each of the 10 LoCoMo conversations, in file order, take the first 5 QA items (file order) that have
`category == 4`, exactly one evidence `dia_id`, that `dia_id` present in the conversation, and a `dia_id`
not already picked for that conversation. That gives 50 questions, 5 per conversation.
No question was picked or dropped based on how any system did on it.

Known dataset quirks kept as-is (the set is frozen): for some items the gold turn does not contain the
answer in words (e.g. `p09`, `p17`, `p28`, `p40`, where the answer lives in an image caption or another turn).
Those are LoCoMo's labels. They are counted the same way for every system.

## Rewrite method
Each cue was rewritten by hand (no LLM, no API) so it shares **no content word** with its gold turn.
The gold turn is the exact string the harness ingests: `"{speaker}: {text}"`. So the speaker's name is
off-limits too, and cues refer to people by role ("she", "the candidate", "the mechanic").

"Content word" is defined by `lexnorm.content_stems`:
1. lowercase, drop apostrophes, split on non-alphanumerics;
2. drop 1-character tokens and the stopword list in `lexnorm.py`;
3. strip one suffix from a fixed list (`-ation`, `-ing`, `-ed`, `-er`, `-s`, ...), collapse a doubled final
   consonant, drop a trailing `e`.

A cue passes if `content_stems(cue) ∩ content_stems(gold_turn) == ∅`. Rewrites try to keep the question's
intent (what is asked), using synonyms or role descriptions. Overlap is only checked against the gold turn,
so a cue may still share words with other turns in the conversation (distractors).

## Verify
```
python benchmarks/paraphrase/check_cues.py --locomo /path/to/locomo10.json
python -m pytest -q benchmarks/paraphrase/test_cues.py
```
`check_cues.py` re-reads the gold turns from LoCoMo (it does not trust the text in the cue file), checks that
the `dia_id` is the question's only evidence, checks zero overlap, and prints the sha256. A changed cue file
means a new version (`cues_v2.json`), not an edit to v1.

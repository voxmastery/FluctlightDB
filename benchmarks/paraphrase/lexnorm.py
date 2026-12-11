"""Shared normalizer for the M1 paraphrase cue set (v1).

content_stems(text): lowercase -> split on non-alphanumerics -> drop stopwords
and 1-char tokens -> simple suffix stemming. Two strings "share a content
word" iff their content_stems sets intersect. Frozen with cues_v1.json; do not
change without bumping the cue-set version.
"""
import re

STOPWORDS = frozenset("""
a about above after again against all am an and any are aren't as at be because
been before being below between both but by can could did didn do does doesn
doing don down during each few for from further had has have having he her here
hers herself him himself his how i if in into is isn it its itself just me more
most my myself no nor not now of off on once only or other our ours ourselves out
over own same she should so some such than that the their theirs them themselves
then there these they this those through to too under until up very was wasn we
were weren what when where which while who whom why will with won would you your
yours yourself yourselves s t d ll m re ve y o also get got go going really yeah
oh hey hi wow just like lot lots one thing things way much many well yes
""".split())

_SUFFIXES = ("ational", "ization", "fulness", "ousness", "iveness", "ations",
             "ation", "ments", "ment", "ness", "ings", "ing", "edly", "ied",
             "ies", "ers", "er", "ed", "ly", "es", "s")


def stem(tok: str) -> str:
    for suf in _SUFFIXES:
        if tok.endswith(suf) and len(tok) - len(suf) >= 3:
            tok = tok[: -len(suf)]
            break
    # collapse doubled final consonant (running -> runn -> run)
    if len(tok) >= 4 and tok[-1] == tok[-2] and tok[-1] not in "aeiouls":
        tok = tok[:-1]
    if tok.endswith("e") and len(tok) >= 4:
        tok = tok[:-1]
    return tok


def content_stems(text: str) -> set:
    toks = re.findall(r"[a-z0-9]+", text.lower().replace("’", "'").replace("'", ""))
    return {stem(t) for t in toks if len(t) > 1 and t not in STOPWORDS}

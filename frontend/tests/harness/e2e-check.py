#!/usr/bin/env python3
"""Verify an E2E run by reading the app's SQLite DB (read-only) -- the same data the UI shows.

usage: e2e-check.py --db DB --title TITLE [--reference-file F --threshold 0.2]
                    [--expect-speaker You|Them] [--max-words N]
Exit 0 = all assertions hold, 1 = assertion failed, 2 = could not read DB / meeting.
Always invoke with `python3 -I` (isolated mode).
"""
import argparse, json, re, sqlite3, sys


def words(s):
    s = s.lower().replace("-", " ")
    s = re.sub(r"[^\w'\s]", " ", s)
    return s.split()


def wer(ref, hyp):
    r, h = words(ref), words(hyp)
    if not r:
        return 0.0 if not h else 1.0
    prev = list(range(len(h) + 1))
    for i in range(1, len(r) + 1):
        cur = [i] + [0] * len(h)
        for j in range(1, len(h) + 1):
            cur[j] = min(prev[j - 1] + (r[i - 1] != h[j - 1]), prev[j] + 1, cur[j - 1] + 1)
        prev = cur
    return prev[len(h)] / len(r)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--db", required=True)
    ap.add_argument("--title", required=True)
    ap.add_argument("--reference-file")
    ap.add_argument("--threshold", type=float, default=0.20)
    ap.add_argument("--expect-speaker")
    ap.add_argument("--max-words", type=int)
    a = ap.parse_args()
    try:
        con = sqlite3.connect(f"file:{a.db}?mode=ro", uri=True)
        row = con.execute("select id from meetings where title=? order by created_at desc limit 1", (a.title,)).fetchone()
        if not row:
            print(json.dumps({"ok": False, "error": f"no meeting titled {a.title!r} in DB"}))
            return 2
        segs = con.execute(
            "select transcript, speaker from transcripts where meeting_id=? order by audio_start_time, rowid", (row[0],)
        ).fetchall()
    except sqlite3.Error as e:
        print(json.dumps({"ok": False, "error": f"sqlite: {e}"}))
        return 2

    text = " ".join(t for t, _ in segs)
    speakers = sorted({s for _, s in segs if s})
    out = {"meeting_id": row[0], "segments": len(segs), "speakers": speakers, "transcript": text, "failures": []}
    if a.reference_file:
        ref = open(a.reference_file).read().strip()
        out["wer"] = round(wer(ref, text), 4)
        out["threshold"] = a.threshold
        if out["wer"] > a.threshold:
            out["failures"].append(f"WER {out['wer']} > {a.threshold}")
    if a.max_words is not None and len(words(text)) > a.max_words:
        out["failures"].append(f"{len(words(text))} words > max {a.max_words} (expected ~silence)")
    if a.expect_speaker and speakers != [a.expect_speaker]:
        out["failures"].append(f"speakers {speakers} != [{a.expect_speaker!r}]")
    out["ok"] = not out["failures"]
    print(json.dumps(out, indent=2))
    return 0 if out["ok"] else 1


sys.exit(main())

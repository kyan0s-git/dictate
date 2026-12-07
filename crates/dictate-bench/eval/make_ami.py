#!/usr/bin/env python3
"""Add real meetings from the AMI corpus (CC-BY-4.0) to an eval set.

    python3 -I make_ami.py <download dir> <sets dir> [--minutes 10] [MEETING ...]

Default meetings: ES2004a IS1009a TS3003a (AMI full-corpus test split).
The download dir must hold, per meeting:
  <M>.wav   headset mix, https://groups.inf.ed.ac.uk/ami/AMICorpusMirror/amicorpus/<M>/audio/<M>.Mix-Headset.wav
  <M>.rttm  reference turns, https://raw.githubusercontent.com/BUTSpeechFIT/AMI-diarization-setup/main/only_words/rttms/test/<M>.rttm
and, extracted from https://groups.inf.ed.ac.uk/ami/AMICorpusAnnotations/ami_public_manual_1.6.2.zip,
  words/<M>.<A-D>.words.xml   manual word transcripts.

Each meeting is cut to its first --minutes minutes (to bound eval time).
The reference text keeps every word that ends before the cut, ordered by
start time across speakers. Overlapping talk therefore interleaves in the
reference, which adds a little WER that is not the system's fault. Turns
come from the "only_words" RTTMs (speech regions derived from the word
alignments), clipped to the cut and renumbered by first appearance.

Writes ami-<M>.wav, .txt and .turns.json, and appends the cases to
manifest.json in the sets dir.
"""
import json, sys, wave
import xml.etree.ElementTree as ET
from pathlib import Path

SR = 16_000
DEFAULT = ["ES2004a", "IS1009a", "TS3003a"]


def words(dl, m, cut):
    out = []
    for f in sorted((dl / "words").glob(f"{m}.*.words.xml")):
        for w in ET.parse(f).getroot():
            if w.tag != "w" or w.get("punc") == "true" or w.text is None:
                continue
            s, e = float(w.get("starttime", "nan")), float(w.get("endtime", "nan"))
            if e == e and e <= cut:  # e == e: not NaN (a few words lack times)
                out.append((s, w.text.strip()))
    out.sort(key=lambda x: x[0])
    return " ".join(t for _, t in out)


def turns(dl, m, cut):
    ids, out = {}, []
    for line in (dl / f"{m}.rttm").read_text().splitlines():
        p = line.split()
        if len(p) < 8 or p[0] != "SPEAKER":
            continue
        s, d, spk = float(p[3]), float(p[4]), p[7]
        e = min(s + d, cut)
        if s >= cut or e <= s:
            continue
        ids.setdefault(spk, len(ids))
        out.append({"start_ms": int(s * 1000), "end_ms": int(e * 1000), "speaker": ids[spk], "confidence": 1.0})
    out.sort(key=lambda t: t["start_ms"])
    return out, len(ids)


def main():
    args = [a for a in sys.argv[1:]]
    minutes = 10.0
    if "--minutes" in args:
        i = args.index("--minutes")
        minutes = float(args[i + 1])
        del args[i : i + 2]
    dl, sets = Path(args[0]), Path(args[1])
    meetings = args[2:] or DEFAULT
    cut = minutes * 60
    man_path = sets / "manifest.json"
    man = json.loads(man_path.read_text()) if man_path.exists() else {"cases": []}
    man["cases"] = [c for c in man["cases"] if not c["case"].startswith("ami-")]
    for m in meetings:
        with wave.open(str(dl / f"{m}.wav")) as w:
            assert (w.getframerate(), w.getnchannels(), w.getsampwidth()) == (SR, 1, 2), m
            frames = w.readframes(int(cut * SR))
        name = f"ami-{m}"
        with wave.open(str(sets / f"{name}.wav"), "wb") as o:
            o.setnchannels(1)
            o.setsampwidth(2)
            o.setframerate(SR)
            o.writeframes(frames)
        secs = len(frames) / 2 / SR
        text = words(dl, m, secs)
        tr, n = turns(dl, m, secs)
        (sets / f"{name}.txt").write_text(text + "\n")
        (sets / f"{name}.turns.json").write_text(json.dumps(tr))
        man["cases"].append({"case": name, "audio": f"{name}.wav", "kind": "meeting-real", "seconds": round(secs, 1),
                             "speakers": n, "note": f"AMI {m} headset mix, first {secs / 60:.0f} min (CC-BY-4.0)"})
        print(f"{name:28} {secs:6.1f}s  {n} speakers, {len(text.split())} words")
    man_path.write_text(json.dumps(man, indent=2))


if __name__ == "__main__":
    main()

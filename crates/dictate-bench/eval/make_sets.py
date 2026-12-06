#!/usr/bin/env python3
"""Build Dictate's evaluation sets from LibriSpeech (CC-BY-4.0).

    python3 -I make_sets.py <dir with test.clean.parquet, test.other.parquet> <out dir> [--seed 7]

Parquet shards: https://huggingface.co/datasets/openslr/librispeech_asr
(all/test.clean/0000.parquet, all/test.other/0000.parquet).

Writes <out>/<case>.<ext> audio, <case>.txt (reference words),
<case>.turns.json (reference speaker turns, dictate-bench `der` format,
trimmed to speech: see speech_bounds)
and manifest.json. Selection is random but seeded, so sets are reproducible.

Needs: pyarrow, numpy, soundfile, and ffmpeg for the MP3 case.
"""
import io, json, random, subprocess, sys
from pathlib import Path

import numpy as np
import pyarrow.parquet as pq
import soundfile as sf

SR = 16_000


def load(path):
    t = pq.read_table(path, columns=["audio", "text", "speaker_id", "chapter_id", "id"]).to_pylist()
    chapters = {}
    for r in t:
        chapters.setdefault((r["speaker_id"], r["chapter_id"]), []).append(r)
    for v in chapters.values():
        v.sort(key=lambda r: r["id"])
    return chapters


def pcm(row):
    a, sr = sf.read(io.BytesIO(row["audio"]["bytes"]), dtype="float32")
    assert sr == SR, sr
    return a


def speech_bounds(a, floor_db=-35.0):
    """(start, end) seconds of `a` without leading/trailing silence: the first
    and last 20 ms frame within `floor_db` of the loudest frame. LibriSpeech
    utterances carry up to ~0.5 s of silence at each end; leaving it in the
    reference turns scores correctly unlabelled silence as missed speech."""
    f = SR // 50
    n = len(a) // f
    if n == 0:
        return 0.0, len(a) / SR
    rms = np.sqrt(np.mean(a[: n * f].reshape(n, f) ** 2, axis=1))
    loud = np.nonzero(rms > rms.max() * 10 ** (floor_db / 20))[0]
    return loud[0] * f / SR, (loud[-1] + 1) * f / SR


def silence(sec):
    return np.zeros(int(sec * SR), dtype=np.float32)


def lecture(rng, chapters, max_sec):
    key = rng.choice(sorted(k for k, v in chapters.items() if sum(1 for _ in v) >= 8))
    parts, words, t = [], [], 0.0
    for row in chapters[key]:
        a = pcm(row)
        if t + len(a) / SR > max_sec and parts:
            break
        parts += [a, silence(0.4)]
        words.append(row["text"])
        t += len(a) / SR + 0.4
    return np.concatenate(parts), " ".join(words), None, f"speaker {key[0]} chapter {key[1]}"


def meeting(rng, chapters, n_spk, max_sec, overlap=False):
    by_spk = {}
    for (spk, ch), rows in chapters.items():
        by_spk.setdefault(spk, []).extend(rows)
    spks = rng.sample(sorted(by_spk), n_spk)
    queues = {s: rng.sample(by_spk[s], len(by_spk[s])) for s in spks}
    # Turns of 1-3 utterances, never the same speaker twice in a row.
    out = np.zeros(int((max_sec + 60) * SR), dtype=np.float32)
    turns, words, cursor, last, audio_end = [], [], 0.5, None, 0.0
    while cursor < max_sec:
        s = rng.choice([x for x in spks if x != last and queues[x]])
        last = s
        for _ in range(rng.randint(1, 3)):
            if not queues[s]:
                break
            row = queues[s].pop()
            a = pcm(row)
            start = cursor
            i = int(start * SR)
            out[i:i + len(a)] += a
            end = start + len(a) / SR
            audio_end = max(audio_end, end)
            s0, s1 = speech_bounds(a)
            turns.append({"start_ms": int((start + s0) * 1000), "end_ms": int((start + s1) * 1000),
                          "speaker": spks.index(s), "confidence": 1.0})
            words.append(row["text"])
            cursor = end + rng.uniform(0.15, 0.6)
        if overlap and rng.random() < 0.5:
            cursor -= rng.uniform(0.6, 1.5)  # next speaker starts before this one ends
        else:
            cursor += rng.uniform(0.2, 0.8)
    end = int(audio_end * 1000) / 1000 + 0.5
    audio = out[: int(end * SR)]
    peak = np.abs(audio).max()
    if peak > 0.99:
        audio = audio * (0.99 / peak)
    note = f"speakers {spks}" + (" with overlaps" if overlap else "")
    return audio, " ".join(words), turns, note


def babble(rng, chapters, n, snr_db, audio):
    rows = [r for v in chapters.values() for r in v]
    noise = np.zeros_like(audio)
    for _ in range(n):
        a = pcm(rng.choice(rows))
        a = np.tile(a, int(np.ceil(len(audio) / len(a))))[: len(audio)]
        noise += a
    p_sig = np.mean(audio ** 2)
    p_noise = np.mean(noise ** 2)
    noise *= np.sqrt(p_sig / (p_noise * 10 ** (snr_db / 10)))
    mixed = audio + noise
    return mixed * (0.99 / max(0.99, np.abs(mixed).max()))


def main():
    src, out = Path(sys.argv[1]), Path(sys.argv[2])
    seed = int(sys.argv[sys.argv.index("--seed") + 1]) if "--seed" in sys.argv else 7
    rng = random.Random(seed)
    out.mkdir(parents=True, exist_ok=True)
    clean, other = load(src / "test.clean.parquet"), load(src / "test.other.parquet")
    cases = []

    def save(name, audio, text, turns, note, kind, ext="wav"):
        path = out / f"{name}.wav"
        sf.write(path, audio, SR, subtype="PCM_16")
        if ext == "flac48":
            st48 = np.interp(np.arange(0, len(audio), SR / 48_000), np.arange(len(audio)), audio)
            st48 = np.stack([st48, st48 * 0.8], axis=1)
            path.unlink()
            path = out / f"{name}.flac"
            sf.write(path, st48, 48_000, subtype="PCM_24")
        elif ext == "mp3":
            mp3 = out / f"{name}.mp3"
            subprocess.run(["ffmpeg", "-loglevel", "error", "-y", "-i", str(path), "-ar", "44100", "-ac", "2", "-b:a", "96k", str(mp3)], check=True)
            path.unlink()
            path = mp3
        (out / f"{name}.txt").write_text(text + "\n")
        if turns is not None:
            (out / f"{name}.turns.json").write_text(json.dumps(turns))
        cases.append({"case": name, "audio": path.name, "kind": kind, "seconds": round(len(audio) / SR, 1),
                      "speakers": len({t["speaker"] for t in turns}) if turns else 1, "note": note})
        print(f"{name:28} {len(audio)/SR:6.1f}s  {note}")

    for i in range(3):
        save(f"lecture-clean-{i+1}", *lecture(rng, clean, 240), "lecture")
    for i in range(2):
        save(f"lecture-other-{i+1}", *lecture(rng, other, 240), "lecture-hard")
    for n in (2, 3, 4):
        save(f"meeting-{n}spk", *meeting(rng, clean, n, 180), "meeting")
    save("meeting-2spk-other", *meeting(rng, other, 2, 180), "meeting-hard")
    save("meeting-2spk-overlap", *meeting(rng, clean, 2, 150, overlap=True), "meeting-hard")
    a, text, turns, note = meeting(rng, clean, 3, 150)
    save("meeting-3spk-babble10db", babble(rng, other, 4, 10, a), text, turns, note + ", babble at 10 dB SNR", "meeting-hard")
    a, text, turns, note = meeting(rng, clean, 2, 90)
    save("format-flac-48k-stereo", a, text, turns, note, "format", ext="flac48")
    save("format-mp3-44k-stereo", a, text, turns, note, "format", ext="mp3")

    (out / "manifest.json").write_text(json.dumps({"seed": seed, "source": "LibriSpeech test-clean/test-other (CC-BY-4.0)", "cases": cases}, indent=2))


if __name__ == "__main__":
    main()
